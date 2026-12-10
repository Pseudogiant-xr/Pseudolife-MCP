//! Claims never reach a tool result, and a send's receipt is replaced in
//! every copy (§4.4, §4.10).
use super::*;
use serde_json::json;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

fn claim() -> Value {
    json!({"wake_id": 7, "message_id": "m-1", "token": TOKEN, "agent_id": "r1",
           "thread_id": "thread:abc", "env": "env-1", "generation": 2, "count": 1})
}

fn send_result() -> Value {
    json!({"message_id": "m-1", "state": "queued",
           "wake": {"decision": "pending", "reason": "host_starting", "route": "t3"},
           "host_claims": [claim()]})
}

/// A tool result as the daemon renders it (`envelope::success_result`),
/// parsed and raw.
fn rendered(value: &Value) -> (CallToolResult, Option<Value>) {
    let raw = json!({
        "content": [{"type": "text", "text": serde_json::to_string_pretty(value).unwrap()}],
        "isError": false,
        "structuredContent": value,
    });
    (serde_json::from_value(raw.clone()).unwrap(), Some(raw))
}

fn outgoing(result: &CallToolResult, raw: &Option<Value>) -> String {
    format!(
        "{}{}",
        serde_json::to_string(result).unwrap(),
        raw.as_ref().unwrap()
    )
}

#[test]
fn every_copy_loses_its_claims_and_the_token() {
    let (mut result, mut raw) = rendered(&send_result());
    let claims = strip(&mut result, &mut raw);
    assert_eq!(claims, vec![claim()]);
    let out = outgoing(&result, &raw);
    assert!(!out.contains("host_claims"), "{out}");
    assert!(!out.contains(TOKEN), "{out}");
    // What remains is the daemon's result without the key, in both copies.
    let mut expected = send_result();
    expected.as_object_mut().unwrap().remove("host_claims");
    assert_eq!(result.structured_content, Some(expected.clone()));
    let ContentBlock::Text(text) = &result.content[0] else {
        panic!("text block");
    };
    assert_eq!(text.text, serde_json::to_string_pretty(&expected).unwrap());
    assert_eq!(raw.as_ref().unwrap()["structuredContent"], expected);
}

#[test]
fn a_text_copy_that_cannot_be_read_back_is_rebuilt_not_forwarded() {
    let (mut result, mut raw) = rendered(&send_result());
    let garbled = format!("not json: host_claims {TOKEN}");
    if let ContentBlock::Text(text) = &mut result.content[0] {
        text.text = garbled.clone();
    }
    raw.as_mut().unwrap()["content"][0]["text"] = json!(garbled);
    strip(&mut result, &mut raw);
    let out = outgoing(&result, &raw);
    assert!(
        !out.contains("host_claims") && !out.contains(TOKEN),
        "{out}"
    );
    // Without any structured copy, the text is emptied to `{}`.
    let mut bare =
        CallToolResult::success(vec![ContentBlock::text(format!("host_claims: {TOKEN}"))]);
    bare.structured_content = None;
    let mut none = None;
    strip(&mut bare, &mut none);
    let out = serde_json::to_string(&bare).unwrap();
    assert!(!out.contains(TOKEN), "{out}");
}

#[test]
fn a_result_without_claims_is_untouched() {
    let mut plain = send_result();
    plain.as_object_mut().unwrap().remove("host_claims");
    let (mut result, mut raw) = rendered(&plain);
    let before = outgoing(&result, &raw);
    assert!(strip(&mut result, &mut raw).is_empty());
    assert_eq!(outgoing(&result, &raw), before);
}

#[test]
fn only_the_exact_claim_shape_is_run() {
    assert_eq!(
        Claim::parse(&claim()),
        Some(Claim {
            wake_id: 7,
            message_id: "m-1".into(),
            token: TOKEN.into(),
            agent_id: "r1".into(),
            thread_id: "thread:abc".into(),
            env: "env-1".into(),
            generation: 2,
            count: 1,
        })
    );
    // A thread id outside the admitted class still parses: the carrier
    // refuses it and reports that to the daemon.
    let mut dash = claim();
    dash["thread_id"] = json!("-x");
    assert!(Claim::parse(&dash).is_some());
    let near_misses: [(&str, Value); 9] = [
        ("token", json!(TOKEN.to_uppercase())),
        ("token", json!(&TOKEN[..31])),
        ("token", json!(format!("{TOKEN}0"))),
        ("wake_id", json!(0)),
        ("wake_id", json!("7")),
        ("generation", json!(0)),
        ("count", json!(0)),
        ("message_id", json!("")),
        ("env", json!(null)),
    ];
    for (key, value) in near_misses {
        let mut bad = claim();
        bad[key] = value.clone();
        assert_eq!(Claim::parse(&bad), None, "{key}: {value}");
    }
}

#[test]
fn the_final_receipt_replaces_the_provisional_one_in_every_copy() {
    let mut plain = send_result();
    plain.as_object_mut().unwrap().remove("host_claims");
    let (mut result, mut raw) = rendered(&plain);
    assert_eq!(sent_message(&result).as_deref(), Some("m-1"));
    let receipt = json!({"decision": "rung", "reason": "host_sent", "route": "t3"});
    replace_receipt(&mut result, &mut raw, &receipt);
    let mut expected = plain.clone();
    expected["wake"] = receipt.clone();
    assert_eq!(result.structured_content, Some(expected.clone()));
    let ContentBlock::Text(text) = &result.content[0] else {
        panic!("text block");
    };
    assert_eq!(text.text, serde_json::to_string_pretty(&expected).unwrap());
    assert_eq!(raw.as_ref().unwrap()["structuredContent"], expected);
    assert_eq!(
        raw.as_ref().unwrap()["content"][0]["text"],
        json!(serde_json::to_string_pretty(&expected).unwrap())
    );
    // A fan-out result names no single message: no send waits on it.
    let (fanout, _) = rendered(&json!({"receipts": [{"wake": {}}]}));
    assert_eq!(sent_message(&fanout), None);
}
