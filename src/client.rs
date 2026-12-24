use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};

use crate::env::load_env_file;
use crate::errors::{KwtSmsError, API_ERRORS};
use crate::message::clean_message;
use crate::phone::validate_phone_input;
use crate::request::{api_request, BASE_URL, UNKNOWN_OUTCOME_ACTION};
use crate::types::*;

const MAX_BATCH_SIZE: usize = 200;
const BATCH_DELAY_MS: u64 = 500;
const ERR013_BACKOFF_SECS: &[u64] = &[30, 60, 120];
const CLIENT_REF_MAX_LEN: usize = 128;
const CLIENT_REF_MAX_ENTRIES: usize = 1000;

/// What a client reference was used for. The values are compared as they are, so no hash crate is needed.
#[derive(PartialEq)]
struct RefContent {
    numbers: Vec<String>,
    message: String,
    sender: String,
    test_mode: bool,
}

/// `result` is `None` while the send is still running.
struct RefEntry {
    content: RefContent,
    result: Option<Value>,
}

/// Client references kept in memory, oldest first.
#[derive(Default)]
struct RefMemory {
    results: HashMap<String, RefEntry>,
    order: VecDeque<String>,
}

/// Library version, sent in the User-Agent. Read from Cargo.toml at build time.
/// 2026-11-05 14:13 +03: added so kwtSMS can count accounts per integration (#939).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// kwtSMS API client.
///
/// Thread-safe: can be shared across threads via `Arc<KwtSms>`.
///
/// # Example
/// ```no_run
/// use kwtsms::KwtSms;
///
/// let sms = KwtSms::new("rust_username", "rust_password", None, false, None).unwrap();
/// let result = sms.verify();
/// ```
pub struct KwtSms {
    username: String,
    password: String,
    sender_id: String,
    test_mode: bool,
    log_file: String,
    cached_balance: Arc<Mutex<Option<f64>>>,
    cached_purchased: Arc<Mutex<Option<f64>>>,
    // 2026-11-05 14:13 +03: User-Agent sent on every API call, "[app token ]kwtsms-rust/<version>" (#939).
    user_agent: String,
    // Not a public option: tests point it at a local server.
    pub(crate) base_url: String,
    refs: Mutex<RefMemory>,
}

impl KwtSms {
    /// Create a new kwtSMS client.
    ///
    /// # Arguments
    /// - `username`: API username (not your account phone number)
    /// - `password`: API password
    /// - `sender_id`: Sender ID (default: "KWT-SMS"). Case sensitive.
    /// - `test_mode`: If true, messages are queued but not delivered; their credits are held
    ///   until you delete them from the Sending Queue (2026-10-22 15:34 +03: corrected, test sends are not free).
    /// - `log_file`: Path to JSONL log file (None or empty string disables logging).
    pub fn new(
        username: &str,
        password: &str,
        sender_id: Option<&str>,
        test_mode: bool,
        log_file: Option<&str>,
    ) -> Result<Self, KwtSmsError> {
        let username = username.trim().to_string();
        let password = password.trim().to_string();

        if username.is_empty() {
            return Err(KwtSmsError::InvalidInput(
                "Username is required".to_string(),
            ));
        }
        if password.is_empty() {
            return Err(KwtSmsError::InvalidInput(
                "Password is required".to_string(),
            ));
        }

        Ok(KwtSms {
            username,
            password,
            sender_id: sender_id.unwrap_or("KWT-SMS").to_string(),
            test_mode,
            log_file: log_file.unwrap_or("").to_string(),
            cached_balance: Arc::new(Mutex::new(None)),
            cached_purchased: Arc::new(Mutex::new(None)),
            // 2026-11-05 14:13 +03: library token only until with_app_name() is called (#939).
            user_agent: build_user_agent(""),
            base_url: BASE_URL.to_string(),
            refs: Mutex::new(RefMemory::default()),
        })
    }

    /// Create a client from environment variables and/or a `.env` file.
    ///
    /// Reads (in priority order):
    /// 1. Environment variables
    /// 2. `.env` file values
    /// 3. Defaults
    ///
    /// Required: `KWTSMS_USERNAME`, `KWTSMS_PASSWORD`
    /// Optional: `KWTSMS_SENDER_ID` (default "KWT-SMS"), `KWTSMS_TEST_MODE` (default "0"),
    ///           `KWTSMS_LOG_FILE` (default: empty, no log file)
    pub fn from_env(env_file: Option<&str>) -> Result<Self, KwtSmsError> {
        let env_path = env_file.unwrap_or(".env");
        let file_vars = load_env_file(env_path);

        let get_var = |key: &str, default: Option<&str>| -> Option<String> {
            // Priority: env var > .env file > default
            if let Ok(val) = std::env::var(key) {
                if !val.is_empty() {
                    return Some(val);
                }
            }
            if let Some(val) = file_vars.get(key) {
                return Some(val.clone());
            }
            default.map(|d| d.to_string())
        };

        let username = get_var("KWTSMS_USERNAME", None).ok_or_else(|| {
            KwtSmsError::InvalidInput(
                "KWTSMS_USERNAME not found in environment or .env file".to_string(),
            )
        })?;

        let password = get_var("KWTSMS_PASSWORD", None).ok_or_else(|| {
            KwtSmsError::InvalidInput(
                "KWTSMS_PASSWORD not found in environment or .env file".to_string(),
            )
        })?;

        let sender_id = get_var("KWTSMS_SENDER_ID", Some("KWT-SMS")).unwrap();
        let test_mode_str = get_var("KWTSMS_TEST_MODE", Some("0")).unwrap();
        let test_mode = test_mode_str == "1" || test_mode_str.to_lowercase() == "true";
        let log_file = get_var("KWTSMS_LOG_FILE", Some("")).unwrap();

        KwtSms::new(
            &username,
            &password,
            Some(&sender_id),
            test_mode,
            Some(&log_file),
        )
    }

    /// Put the calling app's product token (e.g. "kwtsms-wordpress/3.5.2") in front of the
    /// library token in the User-Agent. The token is sanitized (see [`build_user_agent`]).
    /// 2026-11-05 14:13 +03: added for per-integration counts (#939).
    pub fn with_app_name(mut self, app_name: &str) -> Self {
        self.user_agent = build_user_agent(app_name);
        self
    }

    /// The User-Agent this client sends: "[app token ]kwtsms-rust/<VERSION>".
    /// 2026-11-05 14:13 +03: added for per-integration counts (#939).
    pub fn user_agent(&self) -> &str {
        &self.user_agent
    }

    /// Get the cached balance from the last verify() or successful send().
    pub fn cached_balance(&self) -> Option<f64> {
        self.cached_balance.lock().ok().and_then(|g| *g)
    }

    /// Get the cached purchased credits from the last verify().
    pub fn cached_purchased(&self) -> Option<f64> {
        self.cached_purchased.lock().ok().and_then(|g| *g)
    }

    /// Test credentials and get balance.
    ///
    /// Returns `VerifyResult` with `ok`, `balance`, `purchased`, `error`.
    /// Never panics.
    pub fn verify(&self) -> VerifyResult {
        let payload = json!({
            "username": self.username,
            "password": self.password,
        });

        match api_request(
            &self.base_url,
            "balance",
            &payload,
            &self.log_file,
            &self.user_agent,
        ) {
            Ok(data) => {
                let result = data
                    .get("result")
                    .and_then(|v| v.as_str())
                    .unwrap_or("ERROR");

                if result == "OK" {
                    let available = data.get("available").and_then(|v| v.as_f64());
                    let purchased = data.get("purchased").and_then(|v| v.as_f64());

                    if let Ok(mut bal) = self.cached_balance.lock() {
                        *bal = available;
                    }
                    if let Ok(mut pur) = self.cached_purchased.lock() {
                        *pur = purchased;
                    }

                    VerifyResult {
                        ok: true,
                        balance: available,
                        purchased,
                        error: None,
                    }
                } else {
                    let desc = data
                        .get("description")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Unknown error");
                    let action = data.get("action").and_then(|v| v.as_str()).unwrap_or("");
                    let error_msg = if action.is_empty() {
                        desc.to_string()
                    } else {
                        format!("{} {}", desc, action)
                    };

                    VerifyResult {
                        ok: false,
                        balance: None,
                        purchased: None,
                        error: Some(error_msg),
                    }
                }
            }
            Err(e) => VerifyResult {
                ok: false,
                balance: None,
                purchased: None,
                error: Some(e.to_string()),
            },
        }
    }

    /// Get current balance. Returns `None` on error (falls back to cached value).
    pub fn balance(&self) -> Option<f64> {
        let result = self.verify();
        if result.ok {
            result.balance
        } else {
            self.cached_balance()
        }
    }

    /// Send SMS to one or more phone numbers.
    ///
    /// - Accepts a single number string or a slice of numbers.
    /// - Automatically normalizes and validates all phone numbers.
    /// - Cleans the message (strips emojis, HTML, invisible chars, converts Arabic digits).
    /// - If >200 valid numbers, auto-routes to bulk send with batching.
    /// - Deduplicates normalized numbers.
    ///
    /// # Arguments
    /// - `mobile`: Phone number(s). Single string or comma-separated, or a slice of strings.
    /// - `message`: SMS text.
    /// - `sender`: Override sender ID (None uses default).
    ///
    /// If the request may have reached kwtSMS but no clear answer came back, the result has
    /// code `UNKNOWN_OUTCOME`. Check your account before you send again. It is never retried.
    ///
    /// Numbers blocked by their owner get no SMS and are listed in `blocked-numbers` of an OK
    /// result. When all are blocked the code is `ERR038`.
    pub fn send(
        &self,
        mobile: &[&str],
        message: &str,
        sender: Option<&str>,
    ) -> Result<Value, KwtSmsError> {
        self.send_inner(mobile, message, sender, None)
    }

    /// Same as [`send`](Self::send), with your own reference for this message.
    ///
    /// `client_ref` (1 to 128 characters, for up to 200 numbers) is kept in the memory of this
    /// client only and never sent to the API. A repeat after an OK or `UNKNOWN_OUTCOME` result
    /// returns that result and sends nothing. While the first send runs the repeat returns
    /// `SEND_IN_PROGRESS`. After any other error the reference is free again. The last 1000
    /// references are kept. A reference with more than 200 numbers is an input error and
    /// nothing is sent.
    pub fn send_with_ref(
        &self,
        mobile: &[&str],
        message: &str,
        sender: Option<&str>,
        client_ref: &str,
    ) -> Result<Value, KwtSmsError> {
        if client_ref.is_empty() || client_ref.chars().count() > CLIENT_REF_MAX_LEN {
            return Ok(json!({
                "result": "ERROR",
                "code": "ERR_INVALID_INPUT",
                "description": "client_ref must be 1 to 128 characters. Nothing was sent.",
                "action": "Use a reference of 1 to 128 characters."
            }));
        }
        self.send_inner(mobile, message, sender, Some(client_ref))
    }

    fn send_inner(
        &self,
        mobile: &[&str],
        message: &str,
        sender: Option<&str>,
        client_ref: Option<&str>,
    ) -> Result<Value, KwtSmsError> {
        let cleaned = clean_message(message);
        if cleaned.trim().is_empty() {
            return Ok(json!({
                "result": "ERROR",
                "code": "ERR009",
                "description": "Message is empty after cleaning.",
                "action": API_ERRORS.get("ERR009").unwrap_or(&"")
            }));
        }

        let sender = sender.unwrap_or(&self.sender_id);
        let mut valid_numbers: Vec<String> = Vec::new();
        let mut invalid_entries: Vec<InvalidEntry> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        // Flatten: each entry may be comma-separated
        for &entry in mobile {
            for part in entry.split(',') {
                let part = part.trim();
                if part.is_empty() {
                    continue;
                }
                let (is_valid, error, normalized) = validate_phone_input(part);

                if is_valid {
                    if seen.insert(normalized.clone()) {
                        valid_numbers.push(normalized);
                    }
                } else {
                    invalid_entries.push(InvalidEntry {
                        input: part.to_string(),
                        error: error.unwrap_or_default(),
                    });
                }
            }
        }

        if valid_numbers.is_empty() {
            return Ok(json!({
                "result": "ERROR",
                "code": "ERR_INVALID_INPUT",
                "description": "No valid phone numbers provided.",
                "action": API_ERRORS.get("ERR_INVALID_INPUT").unwrap_or(&""),
                "invalid": invalid_entries.iter().map(|e| json!({"input": e.input, "error": e.error})).collect::<Vec<_>>()
            }));
        }

        if client_ref.is_some() && valid_numbers.len() > MAX_BATCH_SIZE {
            return Ok(json!({
                "result": "ERROR",
                "code": "ERR_INVALID_INPUT",
                "description": "A client_ref covers at most 200 numbers. Nothing was sent.",
                "action": "Send up to 200 numbers per call with a client_ref, or call send() without one.",
                "invalid": invalid_entries.iter().map(|e| json!({"input": e.input, "error": e.error})).collect::<Vec<_>>()
            }));
        }

        if valid_numbers.len() > MAX_BATCH_SIZE {
            return self.send_bulk(&valid_numbers, &cleaned, sender, &invalid_entries);
        }

        let mobile_str = valid_numbers.join(",");

        let payload = json!({
            "username": self.username,
            "password": self.password,
            "sender": sender,
            "mobile": mobile_str,
            "message": cleaned,
            "test": if self.test_mode { "1" } else { "0" },
        });

        let early = client_ref.and_then(|r| {
            // The order of the numbers does not matter; they are already unique.
            let mut numbers = valid_numbers.clone();
            numbers.sort();
            let content = RefContent {
                numbers,
                message: cleaned.clone(),
                sender: sender.to_string(),
                test_mode: self.test_mode,
            };
            self.ref_begin(r, content)
        });
        if let Some(early) = early {
            let mut early = early;
            if !invalid_entries.is_empty() && early["code"] != "SEND_IN_PROGRESS" {
                early["invalid"] =
                    serde_json::to_value(&invalid_entries).unwrap_or(Value::Array(vec![]));
            }
            return Ok(early);
        }

        let mut result = match api_request(
            &self.base_url,
            "send",
            &payload,
            &self.log_file,
            &self.user_agent,
        ) {
            Ok(data) => {
                // Update cached balance from response
                if let Some(bal) = data.get("balance-after").and_then(|v| v.as_f64()) {
                    if let Ok(mut cached) = self.cached_balance.lock() {
                        *cached = Some(bal);
                    }
                }
                data
            }
            Err(KwtSmsError::Api {
                code,
                description,
                action,
            }) => json!({
                "result": "ERROR",
                "code": code,
                "description": description,
                "action": action,
                "invalid": []
            }),
            Err(e) => json!({
                "result": "ERROR",
                "description": e.to_string(),
                "invalid": []
            }),
        };

        if let Some(r) = client_ref {
            self.ref_end(r, &result);
        }

        // Error results always carry "invalid"; OK results only when something was skipped.
        if let Some(obj) = result.as_object_mut() {
            if !invalid_entries.is_empty() || obj.contains_key("invalid") {
                obj.insert(
                    "invalid".to_string(),
                    serde_json::to_value(&invalid_entries).unwrap_or(Value::Array(vec![])),
                );
            }
        }

        Ok(result)
    }

    /// Claim a reference. Returns a result to hand back (nothing is sent), or None to go ahead.
    fn ref_begin(&self, client_ref: &str, content: RefContent) -> Option<Value> {
        let mut refs = self.refs.lock().unwrap_or_else(|e| e.into_inner());
        let mut stored = match refs.results.get(client_ref) {
            None => {
                let entry = RefEntry {
                    content,
                    result: None,
                };
                refs.results.insert(client_ref.to_string(), entry);
                refs.order.push_back(client_ref.to_string());
                // Drop the oldest finished ones; a running send keeps its reference.
                while refs.order.len() > CLIENT_REF_MAX_ENTRIES {
                    let finished = refs
                        .order
                        .iter()
                        .position(|r| refs.results.get(r).is_some_and(|e| e.result.is_some()));
                    let Some(oldest) = finished.and_then(|i| refs.order.remove(i)) else {
                        break;
                    };
                    refs.results.remove(&oldest);
                }
                return None;
            }
            Some(entry) if entry.content != content => {
                return Some(json!({
                    "result": "ERROR",
                    "code": "REFERENCE_REUSED",
                    "description": "This client reference was already used for a different message.",
                    "action": "Use a new reference for each new message."
                }))
            }
            Some(RefEntry { result: None, .. }) => {
                return Some(json!({
                    "result": "ERROR",
                    "code": "SEND_IN_PROGRESS",
                    "description": "A send with this client_ref is still running. Nothing was sent.",
                    "action": "Wait for the first send to finish before you use this client_ref again."
                }))
            }
            Some(RefEntry {
                result: Some(result),
                ..
            }) => result.clone(),
        };
        if stored["result"] == "OK" {
            stored["already_sent"] = json!(true);
            stored["note"] = json!("Already sent with this client_ref. Nothing was sent again.");
        }
        Some(stored)
    }

    /// Keep an OK or unknown result for the reference; forget it after any other error.
    fn ref_end(&self, client_ref: &str, result: &Value) {
        let mut refs = self.refs.lock().unwrap_or_else(|e| e.into_inner());
        if result["result"] == "OK" || result["code"] == "UNKNOWN_OUTCOME" {
            if let Some(slot) = refs.results.get_mut(client_ref) {
                let mut kept = result.clone();
                // Skipped numbers belong to each call, not to the stored result.
                if let Some(obj) = kept.as_object_mut() {
                    obj.remove("invalid");
                }
                slot.result = Some(kept);
            }
        } else {
            refs.results.remove(client_ref);
            refs.order.retain(|r| r != client_ref);
        }
    }

    /// Convenience: send to a single number string (may be comma-separated).
    pub fn send_one(
        &self,
        mobile: &str,
        message: &str,
        sender: Option<&str>,
    ) -> Result<Value, KwtSmsError> {
        self.send(&[mobile], message, sender)
    }

    /// Bulk send: auto-batches >200 numbers with delay.
    fn send_bulk(
        &self,
        numbers: &[String],
        message: &str,
        sender: &str,
        invalid_entries: &[InvalidEntry],
    ) -> Result<Value, KwtSmsError> {
        let batches: Vec<&[String]> = numbers.chunks(MAX_BATCH_SIZE).collect();
        let total_batches = batches.len() as u32;

        let mut msg_ids: Vec<String> = Vec::new();
        let mut blocked: Vec<Value> = Vec::new();
        let mut errors: Vec<Value> = Vec::new();
        let mut total_numbers: u32 = 0;
        // 2026-12-03 21:50 +03: f64, decimal credits (#2172)
        let mut total_points: f64 = 0.0;
        let mut last_balance: Option<f64> = None;
        let mut successes: u32 = 0;

        for (i, batch) in batches.iter().enumerate() {
            if i > 0 {
                thread::sleep(Duration::from_millis(BATCH_DELAY_MS));
            }

            let mobile_str = batch.join(",");
            let payload = json!({
                "username": self.username,
                "password": self.password,
                "sender": sender,
                "mobile": mobile_str,
                "message": message,
                "test": if self.test_mode { "1" } else { "0" },
            });

            let batch_result = self.send_batch_with_retry(&payload, i as u32 + 1);

            match batch_result {
                Ok(data) => {
                    let result = data
                        .get("result")
                        .and_then(|v| v.as_str())
                        .unwrap_or("ERROR");

                    if result == "OK" {
                        successes += 1;
                        if let Some(id) = data.get("msg-id").and_then(|v| v.as_str()) {
                            msg_ids.push(id.to_string());
                        }
                        if let Some(n) = data.get("numbers").and_then(|v| v.as_u64()) {
                            total_numbers += n as u32;
                        }
                        if let Some(p) = data.get("points-charged").and_then(|v| v.as_f64()) {
                            total_points += p;
                        }
                        if let Some(b) = data.get("balance-after").and_then(|v| v.as_f64()) {
                            last_balance = Some(b);
                        }
                        if let Some(list) = data.get("blocked-numbers").and_then(|v| v.as_array()) {
                            blocked.extend(list.iter().cloned());
                        }
                    } else {
                        let code = data
                            .get("code")
                            .and_then(|v| v.as_str())
                            .unwrap_or("UNKNOWN");
                        let desc = data
                            .get("description")
                            .and_then(|v| v.as_str())
                            .unwrap_or("Unknown error");
                        errors.push(json!({
                            "batch": i + 1,
                            "code": code,
                            "description": desc
                        }));
                    }
                }
                // An API code or an unknown outcome is reported as it is; the next batch still goes.
                Err(KwtSmsError::Api {
                    code,
                    description,
                    action,
                }) => {
                    errors.push(json!({
                        "batch": i + 1,
                        "code": code,
                        "description": description,
                        "action": action
                    }));
                }
                Err(e) => {
                    errors.push(json!({
                        "batch": i + 1,
                        "code": "NETWORK",
                        "description": e.to_string()
                    }));
                }
            }
        }

        if let Some(bal) = last_balance {
            if let Ok(mut cached) = self.cached_balance.lock() {
                *cached = Some(bal);
            }
        }

        let result_status = if successes == total_batches {
            "OK"
        } else if successes == 0 {
            "ERROR"
        } else {
            "PARTIAL"
        };

        let mut response = json!({
            "result": result_status,
            "bulk": true,
            "batches": total_batches,
            "numbers": total_numbers,
            "points-charged": total_points,
            "balance-after": last_balance,
            "msg-ids": msg_ids,
            "errors": errors,
        });

        if !blocked.is_empty() {
            response["blocked-numbers"] = Value::Array(blocked);
        }

        // Nothing accepted and at least one batch lost: the whole send is unknown.
        if successes == 0 && errors.iter().any(|e| e["code"] == "UNKNOWN_OUTCOME") {
            response["code"] = json!("UNKNOWN_OUTCOME");
            response["description"] = json!("No batch was confirmed. See errors.");
            response["action"] = json!(UNKNOWN_OUTCOME_ACTION);
        }

        if !invalid_entries.is_empty() {
            if let Some(obj) = response.as_object_mut() {
                obj.insert(
                    "invalid".to_string(),
                    serde_json::to_value(invalid_entries).unwrap_or(Value::Array(vec![])),
                );
            }
        }

        Ok(response)
    }

    /// Send a single batch with ERR013 retry logic.
    fn send_batch_with_retry(
        &self,
        payload: &Value,
        _batch_num: u32,
    ) -> Result<Value, KwtSmsError> {
        let mut last_result = api_request(
            &self.base_url,
            "send",
            payload,
            &self.log_file,
            &self.user_agent,
        );

        for backoff in ERR013_BACKOFF_SECS {
            match &last_result {
                Ok(data) => {
                    let code = data.get("code").and_then(|v| v.as_str()).unwrap_or("");
                    if code != "ERR013" {
                        return last_result;
                    }
                    // ERR013: queue full, retry with backoff
                    thread::sleep(Duration::from_secs(*backoff));
                    last_result = api_request(
                        &self.base_url,
                        "send",
                        payload,
                        &self.log_file,
                        &self.user_agent,
                    );
                }
                Err(_) => return last_result,
            }
        }

        last_result
    }

    /// Send, resending on ERR028 up to `max_retries` times (0 = no retry),
    /// waiting 10 seconds (the default Duplicate SMS window) between attempts.
    ///
    /// ERR028 only happens when Duplicate SMS protection is on for the account:
    /// a number in the request was sent the same message within the account's
    /// window, so the whole request was rejected and nothing was charged. The
    /// window is set per account; use [`send_with_retry_wait`](Self::send_with_retry_wait)
    /// if yours is not 10 seconds.
    /// Only retries ERR028. All other errors return immediately.
    ///
    /// **Note:** This method blocks the calling thread with `thread::sleep`.
    /// If used from an async runtime, wrap in `tokio::task::spawn_blocking`.
    // 2026-10-22 15:34 +03: wait is no longer a hardcoded 16 s; ERR028 is opt-in per account
    // with a per-account window (10 s default). Delegates to send_with_retry_wait.
    pub fn send_with_retry(
        &self,
        mobile: &[&str],
        message: &str,
        sender: Option<&str>,
        max_retries: u32,
    ) -> Result<Value, KwtSmsError> {
        self.send_with_retry_wait(
            mobile,
            message,
            sender,
            max_retries,
            Duration::from_secs(10),
        )
    }

    /// Same as [`send_with_retry`](Self::send_with_retry), with the wait between
    /// ERR028 retries given explicitly (set it to your account's Duplicate SMS window).
    // 2026-10-22 15:34 +03: added so the ERR028 wait matches the account's own window.
    pub fn send_with_retry_wait(
        &self,
        mobile: &[&str],
        message: &str,
        sender: Option<&str>,
        max_retries: u32,
        wait: Duration,
    ) -> Result<Value, KwtSmsError> {
        let mut result = self.send(mobile, message, sender)?;

        for _ in 0..max_retries {
            let code = result.get("code").and_then(|v| v.as_str()).unwrap_or("");
            if code != "ERR028" {
                return Ok(result);
            }
            thread::sleep(wait);
            result = self.send(mobile, message, sender)?;
        }

        Ok(result)
    }

    /// Validate phone numbers via the API.
    ///
    /// Pre-validates locally first. Invalid numbers are collected in `rejected`
    /// and never sent to the API.
    pub fn validate(&self, phones: &[&str]) -> Result<Value, KwtSmsError> {
        let mut valid_numbers: Vec<String> = Vec::new();
        let mut rejected: Vec<InvalidEntry> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        for &phone in phones {
            for part in phone.split(',') {
                let part = part.trim();
                if part.is_empty() {
                    continue;
                }
                let (is_valid, error, normalized) = validate_phone_input(part);
                if is_valid {
                    if seen.insert(normalized.clone()) {
                        valid_numbers.push(normalized);
                    }
                } else {
                    rejected.push(InvalidEntry {
                        input: part.to_string(),
                        error: error.unwrap_or_default(),
                    });
                }
            }
        }

        if valid_numbers.is_empty() {
            return Ok(json!({
                "ok": [],
                "er": [],
                "nr": [],
                "raw": null,
                "error": "No valid phone numbers to validate.",
                "rejected": rejected.iter().map(|e| json!({"input": e.input, "error": e.error})).collect::<Vec<_>>()
            }));
        }

        let mobile_str = valid_numbers.join(",");
        let payload = json!({
            "username": self.username,
            "password": self.password,
            "mobile": mobile_str,
        });

        match api_request(
            &self.base_url,
            "validate",
            &payload,
            &self.log_file,
            &self.user_agent,
        ) {
            Ok(data) => {
                let result = data
                    .get("result")
                    .and_then(|v| v.as_str())
                    .unwrap_or("ERROR");

                if result == "OK" {
                    let mobile_data = data.get("mobile").cloned().unwrap_or(json!({}));
                    let ok_list = mobile_data
                        .get("OK")
                        .and_then(|v| v.as_array())
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_str().map(String::from))
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    let er_list = mobile_data
                        .get("ER")
                        .and_then(|v| v.as_array())
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_str().map(String::from))
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    let nr_list = mobile_data
                        .get("NR")
                        .and_then(|v| v.as_array())
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_str().map(String::from))
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();

                    Ok(json!({
                        "ok": ok_list,
                        "er": er_list,
                        "nr": nr_list,
                        "raw": data,
                        "error": null,
                        "rejected": rejected.iter().map(|e| json!({"input": e.input, "error": e.error})).collect::<Vec<_>>()
                    }))
                } else {
                    let desc = data
                        .get("description")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Unknown error");
                    let action = data.get("action").and_then(|v| v.as_str()).unwrap_or("");
                    let error_msg = if action.is_empty() {
                        desc.to_string()
                    } else {
                        format!("{} {}", desc, action)
                    };

                    Ok(json!({
                        "ok": [],
                        "er": [],
                        "nr": [],
                        "raw": data,
                        "error": error_msg,
                        "rejected": rejected.iter().map(|e| json!({"input": e.input, "error": e.error})).collect::<Vec<_>>()
                    }))
                }
            }
            Err(e) => Ok(json!({
                "ok": [],
                "er": [],
                "nr": [],
                "raw": null,
                "error": e.to_string(),
                "rejected": rejected.iter().map(|e| json!({"input": e.input, "error": e.error})).collect::<Vec<_>>()
            })),
        }
    }

    /// List registered sender IDs.
    pub fn senderids(&self) -> Result<Value, KwtSmsError> {
        let payload = json!({
            "username": self.username,
            "password": self.password,
        });

        match api_request(
            &self.base_url,
            "senderid",
            &payload,
            &self.log_file,
            &self.user_agent,
        ) {
            Ok(mut data) => {
                // Normalize response structure
                let result = data
                    .get("result")
                    .and_then(|v| v.as_str())
                    .unwrap_or("ERROR")
                    .to_string();

                if result == "OK" {
                    // API returns "senderid" (singular), normalize to "senderids" (plural)
                    let senderids = data.get("senderid").cloned().unwrap_or(json!([]));
                    if let Some(obj) = data.as_object_mut() {
                        obj.insert("senderids".to_string(), senderids);
                    }
                }

                Ok(data)
            }
            Err(KwtSmsError::Api {
                code,
                description,
                action,
            }) => Ok(json!({
                "result": "ERROR",
                "code": code,
                "description": description,
                "action": action
            })),
            Err(e) => Ok(json!({
                "result": "ERROR",
                "description": e.to_string()
            })),
        }
    }

    /// List active country prefixes.
    pub fn coverage(&self) -> Result<Value, KwtSmsError> {
        let payload = json!({
            "username": self.username,
            "password": self.password,
        });

        match api_request(
            &self.base_url,
            "coverage",
            &payload,
            &self.log_file,
            &self.user_agent,
        ) {
            Ok(data) => Ok(data),
            Err(KwtSmsError::Api {
                code,
                description,
                action,
            }) => Ok(json!({
                "result": "ERROR",
                "code": code,
                "description": description,
                "action": action
            })),
            Err(e) => Ok(json!({
                "result": "ERROR",
                "description": e.to_string()
            })),
        }
    }

    /// Get message queue status.
    pub fn status(&self, msg_id: &str) -> Result<Value, KwtSmsError> {
        if msg_id.trim().is_empty() {
            return Ok(json!({
                "result": "ERROR",
                "code": "ERR_INVALID_INPUT",
                "description": "Message ID is required."
            }));
        }

        let payload = json!({
            "username": self.username,
            "password": self.password,
            "msgid": msg_id,
        });

        match api_request(
            &self.base_url,
            "status",
            &payload,
            &self.log_file,
            &self.user_agent,
        ) {
            Ok(data) => Ok(data),
            Err(KwtSmsError::Api {
                code,
                description,
                action,
            }) => Ok(json!({
                "result": "ERROR",
                "code": code,
                "description": description,
                "action": action
            })),
            Err(e) => Ok(json!({
                "result": "ERROR",
                "description": e.to_string()
            })),
        }
    }

    /// Get delivery report (international numbers only).
    pub fn dlr(&self, msg_id: &str) -> Result<Value, KwtSmsError> {
        if msg_id.trim().is_empty() {
            return Ok(json!({
                "result": "ERROR",
                "code": "ERR_INVALID_INPUT",
                "description": "Message ID is required."
            }));
        }

        let payload = json!({
            "username": self.username,
            "password": self.password,
            "msgid": msg_id,
        });

        match api_request(
            &self.base_url,
            "dlr",
            &payload,
            &self.log_file,
            &self.user_agent,
        ) {
            Ok(data) => Ok(data),
            Err(KwtSmsError::Api {
                code,
                description,
                action,
            }) => Ok(json!({
                "result": "ERROR",
                "code": code,
                "description": description,
                "action": action
            })),
            Err(e) => Ok(json!({
                "result": "ERROR",
                "description": e.to_string()
            })),
        }
    }
}

/// Build the User-Agent from an optional app token. The token is caller input, so control
/// characters (CR/LF would split the header) are removed, whitespace runs become '-', leading and
/// trailing '-' are trimmed, and it is cut to 64 bytes on a character boundary. Empty gives the
/// library token only. Non-ASCII characters are dropped as well: ureq rejects such a header
/// (BadHeader), which would fail every request.
/// 2026-11-05 14:13 +03: added for per-integration counts (#939).
/// 2026-11-05 14:17 +03: drop non-ASCII, probe showed ureq returns BadHeader for it (#939).
pub fn build_user_agent(app_name: &str) -> String {
    let no_ctrl: String = app_name
        .chars()
        .filter(|c| !c.is_control() && (c.is_ascii() || c.is_whitespace()))
        .collect();
    let dashed = no_ctrl.split_whitespace().collect::<Vec<_>>().join("-");
    let mut app = dashed.trim_matches('-');
    if app.len() > 64 {
        let mut end = 64;
        while !app.is_char_boundary(end) {
            end -= 1;
        }
        app = app[..end].trim_end_matches('-');
    }
    let lib = format!("kwtsms-rust/{}", VERSION);
    if app.is_empty() {
        lib
    } else {
        format!("{} {}", app, lib)
    }
}

impl std::fmt::Debug for KwtSms {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KwtSms")
            .field("username", &self.username)
            .field("password", &"***")
            .field("sender_id", &self.sender_id)
            .field("test_mode", &self.test_mode)
            .field("log_file", &self.log_file)
            .finish()
    }
}
