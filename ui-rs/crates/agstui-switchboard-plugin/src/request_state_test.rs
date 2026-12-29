use super::{Phase, RequestLifecycle, Update};
use state_machine_core::{StateMachine, TransitionError, check_state_machine_transitions};

#[test]
fn request_table_rejects_stale_attempts_and_terminal_updates() {
    let phases = [
        Phase::Offered,
        Phase::Attempt {
            operation: "a".into(),
            number: 2,
        },
        Phase::Refused("invalid".into()),
        Phase::Ended,
    ];
    let events = [
        Update::Attempt("a".into(), 3),
        Update::Refused("invalid".into()),
        Update::Correct,
        Update::End,
    ];
    let cases = phases.iter().flat_map(|state| {
        events
            .iter()
            .cloned()
            .map(move |event| (state.clone(), event))
    });
    assert_eq!(
        check_state_machine_transitions::<RequestLifecycle>(cases),
        Ok(())
    );
    assert!(matches!(
        RequestLifecycle::transition(&phases[1], Update::Attempt("a".into(), 1)),
        Err(TransitionError::Domain(_))
    ));
    for event in events {
        assert!(matches!(
            RequestLifecycle::transition(&Phase::Ended, event),
            Err(TransitionError::NotAllowed { .. })
        ));
    }
}
