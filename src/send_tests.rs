//! Unknown outcome and client reference, against a local HTTP server. Nothing leaves this machine.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use serde_json::Value;

use crate::request::not_sent;
use crate::KwtSms;

const OK: &str =
    r#"{"result":"OK","msg-id":"m1","numbers":1,"points-charged":1,"balance-after":9}"#;

#[derive(Clone, Copy)]
enum Reply {
    Http(u16, &'static str),
    /// Read the whole request, then close without a word.
    Close,
    /// Close with part of the request unread, which resets the connection.
    Reset,
    /// Never answer.
    Silence,
    /// Answer OK after a short delay.
    Slow,
    /// Answer OK only once RELEASE is set.
    Hold,
}

static RELEASE: AtomicBool = AtomicBool::new(false);

/// Number for a mock send; never a literal in the source.
fn number(i: u64) -> String {
    format!("9655{:07}", i)
}

fn read_request(stream: &mut TcpStream) {
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = stream.read(&mut buf).unwrap_or(0);
        if n == 0 {
            return;
        }
        data.extend_from_slice(&buf[..n]);
        let text = String::from_utf8_lossy(&data);
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head
                .lines()
                .filter_map(|l| l.split_once(':'))
                .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, v)| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if body.len() >= length {
                return;
            }
        }
    }
}

fn answer(stream: &mut TcpStream, status: u16, body: &str) {
    let _ = write!(
        stream,
        "HTTP/1.1 {} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nLocation: /again\r\nConnection: close\r\n\r\n{}",
        status,
        body.len(),
        body
    );
}

/// Serve the replies in order (the last one repeats). Returns the client and the request count.
fn client(replies: Vec<Reply>) -> (KwtSms, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let i = seen.fetch_add(1, Ordering::SeqCst);
            let reply = replies[i.min(replies.len() - 1)];
            thread::spawn(move || {
                if let Reply::Reset = reply {
                    let mut one = [0u8; 1];
                    let _ = stream.read(&mut one);
                    thread::sleep(Duration::from_millis(100));
                    return;
                }
                read_request(&mut stream);
                match reply {
                    Reply::Http(status, body) => answer(&mut stream, status, body),
                    Reply::Silence => thread::sleep(Duration::from_secs(20)),
                    Reply::Slow => {
                        thread::sleep(Duration::from_millis(500));
                        answer(&mut stream, 200, OK);
                    }
                    Reply::Hold => {
                        while !RELEASE.load(Ordering::SeqCst) {
                            thread::sleep(Duration::from_millis(20));
                        }
                        answer(&mut stream, 200, OK);
                    }
                    Reply::Close | Reply::Reset => {}
                }
            });
        }
    });
    (client_at(format!("http://{}", address)), count)
}

fn client_at(base_url: String) -> KwtSms {
    let mut sms = KwtSms::new("rust_username", "rust_password", None, true, None).unwrap();
    sms.base_url = base_url;
    sms
}

fn send(sms: &KwtSms) -> Value {
    sms.send(&[&number(1)], "Hello", None).unwrap()
}

fn send_ref(sms: &KwtSms, r: &str) -> Value {
    sms.send_with_ref(&[&number(1)], "Hello", None, r).unwrap()
}

fn assert_unknown(reply: Reply) {
    let (sms, count) = client(vec![reply]);
    let result = send(&sms);
    assert_eq!(result["result"], "ERROR");
    assert_eq!(result["code"], "UNKNOWN_OUTCOME", "{}", result);
    assert_eq!(result["action"], crate::request::UNKNOWN_OUTCOME_ACTION);
    assert!(!result["description"].as_str().unwrap().is_empty());
    thread::sleep(Duration::from_millis(200));
    assert_eq!(count.load(Ordering::SeqCst), 1, "the send was repeated");
}

#[test]
fn read_timeout_is_unknown() {
    assert_unknown(Reply::Silence);
}

#[test]
fn closed_or_reset_connection_is_unknown() {
    assert_unknown(Reply::Close);
    assert_unknown(Reply::Reset);
}

#[test]
fn unclear_replies_are_unknown() {
    assert_unknown(Reply::Http(500, "<html>oops</html>"));
    assert_unknown(Reply::Http(502, ""));
    assert_unknown(Reply::Http(503, r#"{"result":"ERROR"}"#));
    assert_unknown(Reply::Http(500, OK));
    assert_unknown(Reply::Http(200, ""));
    assert_unknown(Reply::Http(200, "not json"));
    assert_unknown(Reply::Http(200, "{}"));
    assert_unknown(Reply::Http(200, "[1]"));
    assert_unknown(Reply::Http(403, "blocked"));
    assert_unknown(Reply::Http(307, ""));
}

#[test]
fn api_error_codes_stay() {
    for status in [200, 403, 500] {
        let (sms, _) = client(vec![Reply::Http(
            status,
            r#"{"result":"ERROR","code":"ERR010","description":"Zero balance."}"#,
        )]);
        let result = send(&sms);
        assert_eq!(result["code"], "ERR010", "HTTP {}", status);
        assert_eq!(result["description"], "Zero balance.");
    }
}

#[test]
fn refused_connection_and_unknown_host_stay_network_errors() {
    let address = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    for url in [
        format!("http://{}", address),
        "http://no-such-host.invalid".to_string(),
    ] {
        let result = send(&client_at(url.clone()));
        assert_eq!(result["result"], "ERROR");
        assert!(result.get("code").is_none(), "{}: {}", url, result);
        assert!(result["description"]
            .as_str()
            .unwrap()
            .starts_with("Network error"));
    }
}

#[test]
fn failures_before_the_request_left() {
    use std::io::{Error as IoError, ErrorKind};
    use ureq::{Error, Timeout};

    assert!(not_sent(&Error::Timeout(Timeout::Connect)));
    assert!(not_sent(&Error::Timeout(Timeout::Resolve)));
    assert!(not_sent(&Error::HostNotFound));
    assert!(not_sent(&Error::Io(IoError::new(
        ErrorKind::InvalidData,
        "invalid peer certificate: Expired"
    ))));
    assert!(!not_sent(&Error::Timeout(Timeout::Global)));
    assert!(!not_sent(&Error::Timeout(Timeout::RecvResponse)));
    assert!(!not_sent(&Error::Io(IoError::from(
        ErrorKind::ConnectionReset
    ))));
    assert!(!not_sent(&Error::Io(IoError::from(
        ErrorKind::UnexpectedEof
    ))));
}

#[test]
fn other_calls_keep_their_codes() {
    let (sms, _) = client(vec![Reply::Http(500, "oops")]);
    let result = sms.verify();
    assert!(!result.ok);
    assert!(result.error.unwrap().starts_with("Network error"));
    let status = sms.status("m1").unwrap();
    assert!(status.get("code").is_none());
}

#[test]
fn bad_client_ref_sends_nothing() {
    let (sms, count) = client(vec![Reply::Http(200, OK)]);
    for r in [String::new(), "x".repeat(129)] {
        assert_eq!(send_ref(&sms, &r)["code"], "ERR_INVALID_INPUT");
    }
    assert_eq!(count.load(Ordering::SeqCst), 0);
    assert_eq!(send_ref(&sms, &"x".repeat(128))["result"], "OK");
}

#[test]
fn same_ref_after_ok_or_unknown_is_not_sent_again() {
    let (sms, count) = client(vec![Reply::Http(200, OK), Reply::Close]);
    let first = send_ref(&sms, "a");
    let again = send_ref(&sms, "a");
    assert_eq!(again["msg-id"], first["msg-id"]);
    assert_eq!(again["already_sent"], true);

    assert_eq!(send_ref(&sms, "b")["code"], "UNKNOWN_OUTCOME");
    assert_eq!(send_ref(&sms, "b")["code"], "UNKNOWN_OUTCOME");
    assert_eq!(count.load(Ordering::SeqCst), 2);
}

#[test]
fn ref_is_free_after_an_api_or_network_error() {
    let (sms, count) = client(vec![
        Reply::Http(
            200,
            r#"{"result":"ERROR","code":"ERR010","description":"Zero balance."}"#,
        ),
        Reply::Http(200, OK),
    ]);
    assert_eq!(send_ref(&sms, "a")["code"], "ERR010");
    assert_eq!(send_ref(&sms, "a")["result"], "OK");
    assert_eq!(count.load(Ordering::SeqCst), 2);

    let offline = client_at("http://no-such-host.invalid".to_string());
    for _ in 0..2 {
        assert!(send_ref(&offline, "a").get("code").is_none());
    }
}

#[test]
fn same_ref_while_the_first_send_runs() {
    let (sms, count) = client(vec![Reply::Slow]);
    let sms = Arc::new(sms);
    let other = sms.clone();
    let first = thread::spawn(move || send_ref(&other, "a"));
    thread::sleep(Duration::from_millis(150));
    assert_eq!(send_ref(&sms, "a")["code"], "SEND_IN_PROGRESS");
    assert_eq!(first.join().unwrap()["result"], "OK");
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[test]
fn only_the_last_1000_refs_are_kept() {
    let (sms, count) = client(vec![Reply::Http(200, OK)]);
    for i in 0..=1000 {
        send_ref(&sms, &i.to_string());
    }
    assert_eq!(send_ref(&sms, "1000")["already_sent"], true);
    assert!(send_ref(&sms, "0").get("already_sent").is_none());
    assert_eq!(count.load(Ordering::SeqCst), 1002);
}

#[test]
fn bulk_with_a_lost_batch_goes_on() {
    let (sms, count) = client(vec![
        Reply::Http(200, OK),
        Reply::Close,
        Reply::Http(200, OK),
    ]);
    let numbers: Vec<String> = (1..=1050).map(number).collect();
    let refs: Vec<&str> = numbers.iter().map(String::as_str).collect();
    let result = sms.send(&refs, "Hello", None).unwrap();
    assert_eq!(result["result"], "PARTIAL");
    assert_eq!(result["batches"], 3);
    assert_eq!(result["msg-ids"].as_array().unwrap().len(), 2);
    assert_eq!(result["errors"][0]["batch"], 2);
    assert_eq!(result["errors"][0]["code"], "UNKNOWN_OUTCOME");
    assert!(result.get("code").is_none());
    assert_eq!(count.load(Ordering::SeqCst), 3);
}

#[test]
fn client_ref_with_more_than_500_numbers_sends_nothing() {
    let (sms, count) = client(vec![Reply::Http(200, OK)]);
    let numbers: Vec<String> = (1..=501).map(number).collect();
    let refs: Vec<&str> = numbers.iter().map(String::as_str).collect();
    let result = sms.send_with_ref(&refs, "Hello", None, "a").unwrap();
    assert_eq!(result["code"], "ERR_INVALID_INPUT");
    assert_eq!(count.load(Ordering::SeqCst), 0);
    assert_eq!(
        sms.send_with_ref(&refs[..200], "Hello", None, "a").unwrap()["result"],
        "OK"
    );
}

#[test]
fn bulk_with_nothing_confirmed_is_unknown() {
    let (sms, _) = client(vec![
        Reply::Close,
        Reply::Http(
            200,
            r#"{"result":"ERROR","code":"ERR010","description":"Zero balance."}"#,
        ),
    ]);
    let numbers: Vec<String> = (1..=501).map(number).collect();
    let refs: Vec<&str> = numbers.iter().map(String::as_str).collect();
    let result = sms.send(&refs, "Hello", None).unwrap();
    assert_eq!(result["result"], "ERROR");
    assert_eq!(result["code"], "UNKNOWN_OUTCOME");
    assert_eq!(result["action"], crate::request::UNKNOWN_OUTCOME_ACTION);
    assert_eq!(result["errors"][1]["code"], "ERR010");
}

#[test]
fn bulk_keeps_api_codes_from_http_errors() {
    let (sms, _) = client(vec![Reply::Http(
        403,
        r#"{"result":"ERROR","code":"ERR010","description":"Zero balance."}"#,
    )]);
    let numbers: Vec<String> = (1..=501).map(number).collect();
    let refs: Vec<&str> = numbers.iter().map(String::as_str).collect();
    let result = sms.send(&refs, "Hello", None).unwrap();
    assert_eq!(result["result"], "ERROR");
    assert_eq!(result["errors"][1]["code"], "ERR010");
}

#[test]
fn redirect_is_unknown_and_not_followed() {
    for status in [301, 302, 303, 307, 308] {
        assert_unknown(Reply::Http(status, OK));
    }
}

#[test]
fn err038_is_final_and_frees_the_ref() {
    let (sms, count) = client(vec![
        Reply::Http(
            406,
            r#"{"result":"ERROR","code":"ERR038","description":"blocked"}"#,
        ),
        Reply::Http(200, OK),
    ]);
    let result = send_ref(&sms, "a");
    assert_eq!(result["result"], "ERROR");
    assert_eq!(result["code"], "ERR038");
    assert_eq!(result["description"], "blocked");
    assert_eq!(result["action"], crate::API_ERRORS["ERR038"]);
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert_eq!(send_ref(&sms, "a")["result"], "OK");
    assert_eq!(count.load(Ordering::SeqCst), 2);
}

#[test]
fn blocked_numbers_are_readable_and_extra_fields_ignored() {
    let (sms, _) = client(vec![
        Reply::Http(
            200,
            r#"{"result":"OK","msg-id":"m1","numbers":1,"blocked-numbers":["96550000002"],"new-field":1}"#,
        ),
        Reply::Http(200, OK),
    ]);
    let typed: crate::SendResult = serde_json::from_value(send(&sms)).unwrap();
    assert_eq!(typed.result, "OK");
    assert_eq!(typed.blocked_numbers, ["96550000002"]);
    let result = send(&sms);
    assert!(result.get("blocked-numbers").is_none());
    let typed: crate::SendResult = serde_json::from_value(result).unwrap();
    assert!(typed.blocked_numbers.is_empty());
}

#[test]
fn blocked_numbers_of_all_batches_are_joined() {
    let (sms, _) = client(vec![
        Reply::Http(
            200,
            r#"{"result":"OK","msg-id":"m1","numbers":199,"blocked-numbers":["96550000001"]}"#,
        ),
        Reply::Http(
            200,
            r#"{"result":"OK","msg-id":"m2","numbers":0,"blocked-numbers":["96550000201"]}"#,
        ),
    ]);
    let numbers: Vec<String> = (1..=501).map(number).collect();
    let refs: Vec<&str> = numbers.iter().map(String::as_str).collect();
    let result = sms.send(&refs, "Hello", None).unwrap();
    let typed: crate::BulkSendResult = serde_json::from_value(result).unwrap();
    assert_eq!(typed.blocked_numbers, ["96550000001", "96550000201"]);
}

fn assert_reused(result: &Value) {
    assert_eq!(result["result"], "ERROR", "{}", result);
    assert_eq!(result["code"], "REFERENCE_REUSED", "{}", result);
    assert_eq!(
        result["description"],
        "This client reference was already used for a different message."
    );
    assert_eq!(
        result["action"],
        "Use a new reference for each new message."
    );
}

#[test]
fn finished_ref_with_other_content_is_refused() {
    let (sms, count) = client(vec![Reply::Http(200, OK), Reply::Close]);
    for (r, kept) in [("a", "OK"), ("b", "ERROR")] {
        assert_eq!(send_ref(&sms, r)["result"], kept);
        let other_number = sms.send_with_ref(&[&number(2)], "Hello", None, r);
        assert_reused(&other_number.unwrap());
        let other_text = sms.send_with_ref(&[&number(1)], "Bye", None, r);
        assert_reused(&other_text.unwrap());
        let other_sender = sms.send_with_ref(&[&number(1)], "Hello", Some("OTHER"), r);
        assert_reused(&other_sender.unwrap());
        assert_eq!(send_ref(&sms, r)["result"], kept);
    }
    assert_eq!(count.load(Ordering::SeqCst), 2);
}

#[test]
fn number_order_and_duplicates_are_the_same_content() {
    let (sms, count) = client(vec![Reply::Http(200, OK)]);
    let (one, two) = (number(1), number(2));
    let send = |numbers: &[&str]| sms.send_with_ref(numbers, "Hello", None, "a").unwrap();
    assert_eq!(send(&[&one, &two])["result"], "OK");
    assert_eq!(send(&[&two, &one, &two])["already_sent"], true);
    assert_reused(&send(&[&one]));
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[test]
fn running_ref_is_compared_and_never_dropped() {
    let (sms, count) = client(vec![Reply::Hold, Reply::Http(200, OK)]);
    let sms = Arc::new(sms);
    let other = sms.clone();
    let first = thread::spawn(move || send_ref(&other, "slow"));
    while count.load(Ordering::SeqCst) == 0 {
        thread::sleep(Duration::from_millis(10));
    }
    let reused = sms.send_with_ref(&[&number(1)], "Bye", None, "slow");
    for i in 0..=1000 {
        send_ref(&sms, &i.to_string());
    }
    let same = send_ref(&sms, "slow");
    RELEASE.store(true, Ordering::SeqCst);
    assert_reused(&reused.unwrap());
    assert_eq!(same["code"], "SEND_IN_PROGRESS", "{}", same);
    assert_eq!(first.join().unwrap()["result"], "OK");
    assert_eq!(count.load(Ordering::SeqCst), 1002);
}

#[test]
fn redirect_null_result_and_5xx_without_err_code_are_unknown() {
    assert_unknown(Reply::Http(
        300,
        r#"{"result":"ERROR","code":"ERR010","description":"x"}"#,
    ));
    assert_unknown(Reply::Http(
        307,
        r#"{"result":"ERROR","code":"ERR010","description":"x"}"#,
    ));
    assert_unknown(Reply::Http(
        307,
        r#"{"result":"OK","msg-id":"m1","numbers":1,"points-charged":1,"balance-after":9}"#,
    ));
    assert_unknown(Reply::Http(200, r#"{"result":null,"code":"ERR010"}"#));
    assert_unknown(Reply::Http(500, r#"{"result":null,"code":"ERR010"}"#));
    assert_unknown(Reply::Http(200, r#"{"result":null}"#));
    assert_unknown(Reply::Http(
        500,
        r#"{"result":"OK","msg-id":"m1","numbers":1,"points-charged":1,"balance-after":9}"#,
    ));
    assert_unknown(Reply::Http(503, r#"{"result":"ERROR","code":"X1"}"#));
}
