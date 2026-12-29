use super::{Event, ModeChange, Phase};
#[test]
fn declared_mode_changes_cover_all_states_and_events() {
    let phases = [
        Phase::Asked,
        Phase::Waiting,
        Phase::Taken,
        Phase::Refused,
        Phase::GivenUp,
    ];
    let events = [
        Event::Slow,
        Event::Applied,
        Event::Rejected,
        Event::Expired,
        Event::Escape,
    ];
    let cases = phases
        .into_iter()
        .flat_map(|phase| events.into_iter().map(move |event| (phase, event)));
    assert_eq!(
        state_machine_core::check_state_machine_transitions::<ModeChange>(cases),
        Ok(())
    );
}
