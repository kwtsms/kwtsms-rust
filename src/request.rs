use crate::errors::{enrich_error, KwtSmsError};
use crate::logger::write_log;
use serde_json::Value;

const BASE_URL: &str = "https://www.kwtsms.com/API";
const TIMEOUT_SECS: u64 = 15;
const _: () = assert!(
    BASE_URL.as_bytes()[0] == b'h'
        && BASE_URL.as_bytes()[1] == b't'
        && BASE_URL.as_bytes()[2] == b't'
        && BASE_URL.as_bytes()[3] == b'p'
        && BASE_URL.as_bytes()[4] == b's',
    "API base URL must use HTTPS"
);

/// 2026-12-09 15:36 +03: prefer *-exact credit fields: the plain key gets the exact value, the *-exact key stays (#2172).
/// Answers without *-exact keys are not changed.
pub(crate) fn prefer_exact_credits(data: &mut Value) {
    for key in ["available", "purchased", "points-charged", "balance-after"] {
        let exact = data
            .get(format!("{}-exact", key))
            .filter(|v| v.is_number())
            .cloned();
        if let (Some(exact), Some(obj)) = (exact, data.as_object_mut()) {
            obj.insert(key.to_string(), exact);
        }
    }
}

/// POST to a kwtSMS API endpoint and return the parsed JSON response.
///
/// - Always POST, never GET
/// - Sets Content-Type and Accept to application/json
/// - Reads 4xx/5xx response bodies (kwtSMS returns JSON in 403 bodies)
/// - 15-second timeout
/// - Enriches ERROR responses with action guidance
/// - Logs every call to JSONL if log_file is not empty
/// - Sends `user_agent` as the User-Agent (2026-11-05 14:13 +03: added, #939)
pub fn api_request(
    endpoint: &str,
    payload: &Value,
    log_file: &str,
    user_agent: &str,
) -> Result<Value, KwtSmsError> {
    let url = format!("{}/{}/", BASE_URL, endpoint);

    let body = match serde_json::to_string(payload) {
        Ok(b) => b,
        Err(e) => return Err(KwtSmsError::Network(format!("JSON serialize error: {}", e))),
    };

    // 2026-11-07 03:04 +03: ureq 3 API (headers via .header(), timeout in the request config). 4xx/5xx come back
    // as Ok with their status (http_status_as_error(false)) so the kwtSMS JSON error body can still be read,
    // as with ureq 2's Error::Status. Task dep-rust-ureq3.
    let result = ureq::post(&url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        // 2026-11-05 14:13 +03: "kwtsms-rust/<version>", prefixed by the app token when given (#939).
        .header("User-Agent", user_agent)
        .config()
        .timeout_global(Some(std::time::Duration::from_secs(TIMEOUT_SECS)))
        .http_status_as_error(false)
        .build()
        .send(body.as_str());

    let mut response = match result {
        Ok(r) => r,
        Err(e) => {
            let err_msg = format!("Network error: {}", e);
            write_log(
                log_file,
                endpoint,
                payload,
                &Value::Null,
                false,
                Some(&err_msg),
            );
            return Err(KwtSmsError::Network(err_msg));
        }
    };
    let status = response.status().as_u16();

    match status {
        200..=399 => {
            let response_body = response
                .body_mut()
                .read_to_string()
                .map_err(|e| KwtSmsError::Network(format!("Failed to read response: {}", e)))?;

            let mut data: Value = serde_json::from_str(&response_body)
                .map_err(|e| KwtSmsError::Network(format!("Invalid JSON response: {}", e)))?;

            // 2026-12-09 15:36 +03: prefer *-exact credit fields (#2172)
            prefer_exact_credits(&mut data);
            enrich_error(&mut data);

            let ok = data
                .get("result")
                .and_then(|v| v.as_str())
                .map(|s| s == "OK")
                .unwrap_or(false);

            write_log(log_file, endpoint, payload, &data, ok, None);

            Ok(data)
        }
        _ => {
            // Read 4xx/5xx response body: kwtSMS returns JSON error details
            let response_body = response
                .body_mut()
                .read_to_string()
                .unwrap_or_else(|_| format!("HTTP {} error", status));

            if let Ok(mut data) = serde_json::from_str::<Value>(&response_body) {
                enrich_error(&mut data);

                write_log(log_file, endpoint, payload, &data, false, None);

                // Return as API error if it has code and description
                if let (Some(code), Some(desc)) = (
                    data.get("code").and_then(|v| v.as_str()),
                    data.get("description").and_then(|v| v.as_str()),
                ) {
                    let action = data
                        .get("action")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    return Err(KwtSmsError::Api {
                        code: code.to_string(),
                        description: desc.to_string(),
                        action,
                    });
                }

                Ok(data)
            } else {
                let err_msg = format!("HTTP {}: {}", status, response_body);
                write_log(
                    log_file,
                    endpoint,
                    payload,
                    &Value::Null,
                    false,
                    Some(&err_msg),
                );
                Err(KwtSmsError::Network(err_msg))
            }
        }
    }
}

// 2026-12-09 15:36 +03: fixtures from the live API answers (#2172)
#[cfg(test)]
mod exact_tests {
    use super::prefer_exact_credits;
    use serde_json::json;

    #[test]
    fn balance_uses_available_exact() {
        let mut d = json!({"result":"OK","available":44,"purchased":0,"available-exact":44.5,"purchased-exact":0});
        prefer_exact_credits(&mut d);
        assert_eq!(d["available"].as_f64(), Some(44.5));
        assert_eq!(d["available-exact"].as_f64(), Some(44.5));
    }

    #[test]
    fn send_uses_exact_fields() {
        let mut d = json!({"result":"OK","numbers":1,"points-charged":3,"points-charged-exact":2.5,"balance-after":44,"balance-after-exact":44.5});
        prefer_exact_credits(&mut d);
        assert_eq!(d["points-charged"].as_f64(), Some(2.5));
        assert_eq!(d["balance-after"].as_f64(), Some(44.5));
    }

    #[test]
    fn answer_without_exact_is_unchanged() {
        let src = json!({"result":"OK","points-charged":3,"balance-after":44,"available":44});
        let mut d = src.clone();
        prefer_exact_credits(&mut d);
        assert_eq!(d, src);
    }
}
