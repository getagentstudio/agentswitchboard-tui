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
    let Render::Show(node) = bar(&active, 48) else {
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
            "2 waiting",
            "1. draft · held: the Router was restarted",
            "2. draft · held: you stopped the turn"
        ]
    );
}

#[test]
fn all_actions_share_a_row_when_they_fit() {
    let mut active = crate::fixture::active();
    active.queue_paused = Some(QueuePauseReason::Restart);
    active.waiting_prompts = vec![waiting_entry(1, "restarted")];
    for (width, expected) in [(120, 1), (24, 2)] {
        let Render::Show(Node::Box { children, .. }) = bar(&active, width) else {
            panic!("missing queue")
        };
        assert_eq!(
            children
                .iter()
                .filter(|node| check_actions(node) > 0)
                .count(),
            expected
        );
    }
}

#[test]
fn side_question_reserves_one_fork_until_delivery_finishes() {
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = PluginHandle::new(crate::SwitchboardPluginState::new(
        crate::ScreenSnapshot::default,
        move |action| tx.send(action).unwrap(),
    ));
    let active = crate::fixture::active();
    assert!(!enabled(&active, FORK));
    for question in ["why?", "next"] {
        assert!(open_question(&handle, active.clone(), question.into()));
        assert!(!open_question(&handle, active.clone(), question.into()));
        assert!(
            matches!(rx.try_recv(),Ok(crate::PluginAction::OpenQuestion{parent,question:q})if q==question&&parent==active.target)
        );
        assert!(rx.try_recv().is_err());
        handle.state().finish_question(&active.target);
    }
}
