// FILE:    tests/credits_test.rs
// CREATED: 2026-12-03 21:50 +03
// TASK:    #2172
// WHAT:    send replies with decimal credit values parse; whole numbers still parse.
// WHY:     points-charged was u32; a decimal value from the API failed to parse the reply.
use kwtsms::SendResult;

#[test]
fn test_send_result_accepts_decimal_points() {
    let r: SendResult = serde_json::from_str(
        r#"{"result":"OK","msg-id":"m1","numbers":1,"points-charged":1.5,"balance-after":998.5,"unix-timestamp":1700000000}"#,
    )
    .unwrap();
    assert_eq!(r.points_charged, Some(1.5));
    assert_eq!(r.balance_after, Some(998.5));
}

#[test]
fn test_send_result_accepts_whole_points() {
    let r: SendResult = serde_json::from_str(
        r#"{"result":"OK","numbers":2,"points-charged":2,"balance-after":998}"#,
    )
    .unwrap();
    assert_eq!(r.points_charged, Some(2.0));
}
