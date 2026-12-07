#![allow(clippy::unwrap_used)]

use super::*;

#[test]
fn only_the_current_connections_data_passes_and_the_next_dial_waits_for_the_old_close() {
    let mut machine = ConnectionMachine::new();
    machine.apply(ConnectionEvent::DestinationKnown).unwrap();
    let first = ConnectionNumber(1);
    machine
        .apply(ConnectionEvent::Authenticated { number: first })
        .unwrap();
    assert_eq!(machine.admit_data(first), DataAdmission::Current);

    machine
        .apply(ConnectionEvent::Lost { number: first })
        .unwrap();
    assert_eq!(machine.admit_data(first), DataAdmission::Dropped);
    // No dial while the old connection is still closing.
    assert_eq!(
        machine.apply(ConnectionEvent::DestinationKnown),
        Err(RefusedConnectionEvent)
    );
    machine
        .apply(ConnectionEvent::OldClosed { number: first })
        .unwrap();
    machine.apply(ConnectionEvent::DestinationKnown).unwrap();
    let second = ConnectionNumber(2);
    machine
        .apply(ConnectionEvent::Authenticated { number: second })
        .unwrap();
    assert_eq!(machine.admit_data(first), DataAdmission::Dropped);
    assert_eq!(machine.admit_data(second), DataAdmission::Current);
    assert_eq!(machine.dropped_data(), 2);
    assert_eq!(machine.refused_events(), 1);
}
