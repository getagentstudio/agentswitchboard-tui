use super::*;
use serde_json::json;

fn waiting_entry(order: u64, reason: &str) -> WaitingPromptSummary {
    serde_json::from_value(json!({
        "entryId":format!("01900000-0000-7000-8000-{order:012}"),"version":7,
        "order":order,"state":"paused","reason":reason,"preview":"draft"
    }))
    .unwrap()
}

fn check_actions(node: &Node) -> usize {
    match node {
        Node::Box { children, .. } => children.iter().map(check_actions).sum(),
        Node::Text {
            spans,
            on_click: Some(_),
            ..
        } if spans.iter().any(|s| s.underline) => {
            for span in spans.iter().filter(|s| s.underline) {
                assert_eq!(span.text.trim(), span.text);
            }
            1
        }
        _ => 0,
    }
}

#[test]
fn mixed_reasons_belong_to_their_own_rows_and_action_padding_is_plain() {
    let mut active = crate::fixture::active();
    active.waiting_prompts = vec![waiting_entry(1, "restarted"), waiting_entry(2, "stopped")];
    let Render::Show(node) = bar(&active) else {
        panic!("missing waiting bar")
    };
    assert!(check_actions(&node) >= 2);
    let Node::Box { children, .. } = node else {
        panic!("missing waiting rows")
    };
    let lines = children
        .iter()
        .filter_map(|node| match node {
            Node::Text { spans, .. } => {
                Some(spans.iter().map(|s| s.text.as_str()).collect::<String>())
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        lines,
        [
            "2 waiting · F9",
            "1. draft · held: the Router was restarted",
            "2. draft · held: you stopped the turn"
        ]
    );
}
