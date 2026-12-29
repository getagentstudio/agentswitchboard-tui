use super::{
    Availability, AvailabilityEvent, AvailabilityMachine, ChatState, ChatTurn, ExecutionOutcome,
    TurnEvent, TurnMachine,
};
use state_machine_core::check_state_machine_transitions;
#[test]
fn every_chat_event_matches_its_table() {
    let states = [
        Availability::Unknown,
        Availability::Open,
        Availability::Closing("a".into()),
        Availability::Closed,
        Availability::Reopening("b".into()),
        Availability::Archived,
    ];
    let events = [
        AvailabilityEvent::Opened,
        AvailabilityEvent::Closed,
        AvailabilityEvent::Archived,
        AvailabilityEvent::Close("c".into()),
        AvailabilityEvent::Reopen("d".into()),
    ];
    assert_eq!(
        check_state_machine_transitions::<AvailabilityMachine>(
            states
                .iter()
                .flat_map(|s| events.iter().cloned().map(move |e| (s.clone(), e)))
        ),
        Ok(())
    );
    let states = [
        ChatTurn::Unknown,
        ChatTurn::Idle,
        ChatTurn::Running("one".into()),
        ChatTurn::Unobserved("one".into()),
        ChatTurn::Ended {
            outcome: ExecutionOutcome::Succeeded,
            idle_at_ms: 4,
        },
    ];
    let events = [
        TurnEvent::Start("two".into()),
        TurnEvent::Finish(ExecutionOutcome::Interrupted, 5),
        TurnEvent::Lost,
        TurnEvent::Idle,
    ];
    assert_eq!(
        check_state_machine_transitions::<TurnMachine>(
            states
                .iter()
                .flat_map(|s| events.iter().cloned().map(move |e| (s.clone(), e)))
        ),
        Ok(())
    );
    let mut chat = ChatState::default();
    assert!(chat.change(AvailabilityEvent::Archived));
    assert!(!chat.change(AvailabilityEvent::Opened));
    assert!(chat.archived());
}
