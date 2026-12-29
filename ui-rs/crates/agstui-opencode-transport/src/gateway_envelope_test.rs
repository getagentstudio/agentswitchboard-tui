use super::{WireRecord, decode_result};
use agentstudio_gateway_contract::observation_records::TranscriptEvent;
use serde_json::{Value, json};

#[test]
fn enforces_both_content_copies_and_reply_identity() {
    let response = |text: &str, is_error: bool| {
        json!({
            "jsonrpc":"2.0","id":"7","result":{
                "content":[{"type":"text","text":text}],
                "isError":is_error,"structuredContent":{"receipt":9007199254740993u64}
            }
        })
        .to_string()
    };
    let valid = response(r#"{"receipt":9007199254740993}"#, false);
    assert_eq!(
        decode_result::<Value>(valid.as_bytes(), "7").unwrap()["receipt"],
        9007199254740993u64
    );
    assert!(decode_result::<Value>(valid.as_bytes(), "8").is_err());
    assert!(
        decode_result::<Value>(
            response(r#"{"receipt":9007199254740992}"#, false).as_bytes(),
            "7"
        )
        .is_err()
    );
    assert!(
        decode_result::<Value>(
            response(r#"{"receipt":9007199254740993}"#, true).as_bytes(),
            "7"
        )
        .is_err()
    );
}

#[test]
fn session_item_raw_tokens_survive_the_wire_tag() {
    let raw = r#"{"id":"\u0061","order":"9007199254740993","size":18446744073709551615}"#;
    let wire = format!(r#"{{"sequence":4,"event":{{"kind":"sessionItem","item":{raw}}}}}"#);
    let record = serde_json::from_str::<WireRecord>(&wire)
        .unwrap()
        .decode()
        .unwrap();
    let TranscriptEvent::SessionItem { item } = record.event else {
        panic!("expected Router item")
    };
    assert_eq!(item.as_str(), raw);
}

#[test]
fn unavailable_transcript_kind_survives_the_gateway_error_envelope() {
    for (kind, expected) in [
        ("notFound", "session not found"),
        ("unavailable", "session unavailable"),
    ] {
        let error = json!({"mcpResult":"error","kind":kind,"message":"private detail"});
        let wire = json!({"jsonrpc":"2.0","id":"1","result":{"isError":true,
            "content":[{"type":"text","text":error.to_string()}],"structuredContent":error}});
        assert_eq!(
            decode_result::<Value>(wire.to_string().as_bytes(), "1").unwrap_err(),
            super::transport(expected)
        );
    }
}

#[test]
fn router_outage_is_distinct_from_a_missing_session_or_an_old_gateway() {
    let error = json!({"mcpResult":"error","kind":"unavailable","message":"Router unreachable"});
    let wire=json!({"jsonrpc":"2.0","id":"1","result":{"isError":true,"content":[{"type":"text","text":error.to_string()}],"structuredContent":error}}).to_string();
    assert!(crate::follow_recovery::router_down(
        &decode_result::<Value>(wire.as_bytes(), "1").unwrap_err()
    ));
    assert!(crate::follow_recovery::router_down(
        &super::capability_reply(wire.as_bytes(), "1").unwrap_err()
    ));
    assert!(!crate::follow_recovery::router_down(
        &decode_result::<Value>(wire.as_bytes(), "2").unwrap_err()
    ));
}

#[test]
fn list_errors_keep_only_actionable_reasons() {
    for (message, expected) in [
        (
            "login-required",
            "This Mac is signed out of Switchboard. Sign in again on this Mac.",
        ),
        (
            "private detail",
            agstui_projection::router_reason_words::REQUEST_FAILED,
        ),
    ] {
        let error = json!({"mcpResult":"error","kind":"unavailable","message":message});
        let wire = json!({"jsonrpc":"2.0","id":"1","result":{"isError":true,"content":[{"type":"text","text":error.to_string()}],"structuredContent":error}});
        let failure = decode_result::<Value>(wire.to_string().as_bytes(), "1").unwrap_err();
        assert_eq!(
            agstui_projection::router_reason_words::request_reason(&failure.to_string()),
            expected
        );
    }
}
