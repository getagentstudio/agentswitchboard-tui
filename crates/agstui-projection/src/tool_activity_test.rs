use super::*;
use crate::fixtures::{bounded, loaded, page, raw, single};
use serde_json::json;
#[test]
fn offline_open_keeps_the_newest_turn_unknown_and_stops_older_calls() {
    let message = |n: u64, turn: &str| {
        single(raw(
            json!({"id":format!("msg{n}"),"order":n.to_string(),"firstSeenAtMs":10,"turn":turn,
    "body":{"kind":"assistant","group":{"id":format!("group{n}"),"order":n.to_string()},"body":{"kind":"message","text":bounded("working")}}}),
        ))
    };
    let projection = loaded(
        Default::default(),
        page(1, vec![message(1, "first"), message(2, "second")]),
    );
    let activity = ToolActivity::default().observed(&projection, true);
    assert_eq!(
        activity.inactive_label(&projection.messages()[0]),
        Some("Stopped")
    );
    assert_eq!(
        activity.inactive_label(&projection.messages()[1]),
        Some("Status unknown")
    );
}
