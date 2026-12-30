use super::*;
use serde_json::json;

fn waiting_entry(order: u64, reason: &str) -> WaitingPromptSummary {
    serde_json::from_value(json!({
        "entryId":format!("01900000-0000-7000-8000-{order:012}"),"version":7,
        "order":order,"state":"paused","reason":reason,"preview":"draft"
    }))
    .unwrap()
}

#[test]
fn mixed_reasons_keep_queue_count_and_individual_explanations() {
    let mut active = crate::fixture::active();
    active.waiting_prompts = vec![waiting_entry(1, "restarted"), waiting_entry(2, "stopped")];
    assert_eq!(waiting_title(&active).as_deref(), Some("2 waiting"));
    assert_ne!(
        reason(&active.waiting_prompts[0], None),
        reason(&active.waiting_prompts[1], None)
    );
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
