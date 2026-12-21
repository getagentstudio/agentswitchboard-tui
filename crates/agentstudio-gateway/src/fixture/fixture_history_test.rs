use agentstudio_gateway_contract::observation_records::{OrderedRecord, TranscriptEvent};

use super::*;
use crate::session::router_item_view::MessageKey;
use agentstudio_gateway_contract::observation_records::RawRouterItem;
use serde_json::value::RawValue;
pub(crate) fn raw(json: String) -> RawRouterItem {
    RawRouterItem::from_raw(RawValue::from_string(json).unwrap())
}

pub(crate) fn user_item(id: &str, order: u64, text: &str) -> RawRouterItem {
    raw(format!(
        r#"{{"id":"{id}","turn":"t","order":"{order}","firstSeenAtMs":1700000000000,"body":{{"kind":"user","body":{{"kind":"message","sender":"","text":{{"cut":false,"text":"{text}"}}}}}}}}"#
    ))
}

pub(crate) fn assistant_item(
    id: &str,
    order: u64,
    group: &str,
    group_order: u64,
    text: &str,
) -> RawRouterItem {
    raw(format!(
        r#"{{"id":"{id}","turn":"t","order":"{order}","firstSeenAtMs":1700000000000,"body":{{"kind":"assistant","group":{{"id":"{group}","order":"{group_order}"}},"body":{{"kind":"message","text":{{"cut":false,"text":"{text}"}}}}}}}}"#
    ))
}

fn usage_item(id: &str, order: u64) -> RawRouterItem {
    raw(format!(
        r#"{{"id":"{id}","turn":"t","order":"{order}","firstSeenAtMs":1700000000000,"body":{{"kind":"session","body":{{"kind":"usage","reading":{{}}}}}}}}"#
    ))
}

fn saved(items: Vec<RawRouterItem>) -> Vec<SavedItem> {
    let records: Vec<OrderedRecord> = items
        .into_iter()
        .zip(1_u64..)
        .map(|(item, sequence)| OrderedRecord {
            sequence,
            event: TranscriptEvent::SessionItem { item },
        })
        .collect();
    items_as_of(&records, u64::MAX)
}

fn ids(messages: &[(MessageKey, Vec<String>)]) -> Vec<Vec<&str>> {
    messages
        .iter()
        .map(|(_, ids)| ids.iter().map(String::as_str).collect())
        .collect()
}

/// From the adversarial review: the source's message grouping (used for search depth and
/// around windows) must agree with the assembler: a usage reading with a user message directly
/// older is a message of its own, as is one with nothing older.
#[test]
fn a_usage_reading_without_an_assistant_group_directly_older_is_its_own_message() {
    let messages = messages_newest_first(&saved(vec![
        assistant_item("a1", 1, "g", 1, "answer"),
        user_item("u2", 2, "question"),
        usage_item("s3", 3),
    ]));
    assert_eq!(ids(&messages), vec![vec!["s3"], vec!["u2"], vec!["a1"]]);

    let alone = messages_newest_first(&saved(vec![usage_item("s1", 1)]));
    assert_eq!(ids(&alone), vec![vec!["s1"]]);

    let joined = messages_newest_first(&saved(vec![
        assistant_item("a1", 1, "g", 1, "answer"),
        usage_item("s2", 2),
    ]));
    assert_eq!(ids(&joined), vec![vec!["a1", "s2"]]);
}
