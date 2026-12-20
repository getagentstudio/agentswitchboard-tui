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
