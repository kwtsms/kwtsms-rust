// FILE:    examples/live_test.rs
// CREATED: 2026-12-09 14:08 +03
// TASK:    #2172 (release check, manager c31035)
// WHAT:    Release live check: verify + one test=1 send through this crate; prints parsed values.
// USAGE:   run by .github/workflows/live-test.yml only (needs KWTSMS_USERNAME, KWTSMS_PASSWORD, KWTSMS_TEST_NUMBER).
use kwtsms::KwtSms;

fn main() {
    let sms = KwtSms::from_env(None).expect("client");
    let v = sms.verify();
    println!("verify ok={} balance={:?}", v.ok, v.balance);
    let to = std::env::var("KWTSMS_TEST_NUMBER").expect("test number");
    let r = sms
        .send_one(&to, "kwtSMS Rust release live test", None)
        .expect("send");
    println!(
        "send result={:?} code={:?} msg-id={:?} points-charged={:?} balance-after={:?}",
        r.get("result"),
        r.get("code"),
        r.get("msg-id"),
        r.get("points-charged"),
        r.get("balance-after")
    );
    if r.get("result").and_then(|x| x.as_str()) != Some("OK") {
        std::process::exit(1);
    }
}
