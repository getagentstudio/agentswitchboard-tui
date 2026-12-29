use super::{ChatConnection, ConnectionEvent, ConnectionMachine, LossCause};
use state_machine_core::check_state_machine_transitions;
#[test]
fn no_event_reopens_a_closed_relay() {
    let states = [
        ChatConnection::Live,
        ChatConnection::Lost {
            since: 2,
            cause: LossCause::Router,
        },
        ChatConnection::Returning { since: 2 },
        ChatConnection::Lost {
            since: 2,
            cause: LossCause::Relay,
        },
    ];
    let events = [
        ConnectionEvent::Return(4),
        ConnectionEvent::Restored,
        ConnectionEvent::Lost(4, LossCause::Link),
        ConnectionEvent::Lost(4, LossCause::Relay),
    ];
    let cases = states
        .into_iter()
        .flat_map(|s| events.into_iter().map(move |e| (s, e)));
    assert_eq!(
        check_state_machine_transitions::<ConnectionMachine>(cases),
        Ok(())
    );
    let mut closed = states[3];
    closed.restored();
    assert_eq!(closed, states[3]);
    let mut lost = states[1];
    lost.lose(5, LossCause::Link);
    assert_eq!(lost, states[1]);
}
