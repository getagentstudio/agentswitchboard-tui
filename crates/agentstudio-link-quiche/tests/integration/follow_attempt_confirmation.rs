//! When the far end being heard confirms a follow attempt (A20, gw/DEL-02
//! hardening): only after the attempt's ask has left on this connection, and
//! never by the packet that ended the attempt before it. Driven on the real
//! `GatewayLink`, turn by turn, with a hand-set clock and no network.

use agentstudio_link_core::{FollowEffect, FollowTerminal};
use agentstudio_link_quiche::{GatewayCommand, GatewayLink, GatewayOutput, NegativeControls};
use agentstudio_link_wire::wire_limits::{FOLLOW_FIRST_FRAME_LIMIT, FOLLOW_OPEN_LIMIT};
use agentstudio_link_wire::{
    EventNumber, FollowEnd, LinkMessage, ScreenFocus, SessionRef, SwitchNumber,
};

use crate::gateway_harness::{Connection, HandSetClock, connect, drain, encoded, step};
use crate::mux_transport::{KIND_RESET, MuxFrame};

const ATTEMPT_LIMIT_MS: u64 = FOLLOW_FIRST_FRAME_LIMIT.as_secs() * 1_000;
const OPEN_LIMIT_MS: u64 = FOLLOW_OPEN_LIMIT.as_secs() * 1_000;

fn quiet_session() -> SessionRef {
    SessionRef {
        session_id: "s-quiet".to_owned(),
        history: 1,
    }
}

/// The screen opens the follow after event 3, certified; the ask goes out.
fn follow_after_three(gateway: &mut GatewayLink, connection: &mut Connection) {
    gateway.push_command(GatewayCommand::OpenFollow {
        session: quiet_session(),
        after: EventNumber(3),
        focus: ScreenFocus {
            switch_number: SwitchNumber(1),
            session: quiet_session(),
        },
    });
    gateway.turn(connection.number, &mut connection.transport, false);
}

/// The daemon ends the newest follow attempt `continue` (its Router could
/// not be reached), and finishes that stream.
fn router_unreachable(connection: &mut Connection) {
    let newest_ask = *connection.follow_asks().last().expect("a follow was asked");
    let ending = encoded(
        connection.number,
        LinkMessage::FollowEnd(FollowEnd::Continue),
    );
    connection.deliver(newest_ask, ending, true);
}

/// A packet with nothing to read on any stream (an acknowledgement).
fn bare_packet(gateway: &mut GatewayLink, connection: &mut Connection) {
    gateway.read(connection.number, &mut connection.transport, true);
}

fn opening_failed(outputs: &[GatewayOutput]) -> bool {
    outputs.contains(&GatewayOutput::Follow(FollowEffect::Ended(
        FollowTerminal::OpeningFailed,
    )))
}

fn attempt_silent(outputs: &[GatewayOutput]) -> bool {
    outputs.contains(&GatewayOutput::Follow(FollowEffect::AttemptSilent))
}

fn connection_lost(outputs: &[GatewayOutput]) -> bool {
    outputs
        .iter()
        .any(|output| matches!(output, GatewayOutput::ConnectionLost { .. }))
}

#[test]
fn every_attempt_ended_continue_keeps_the_opening_limit_and_the_follow_fails_at_it() {
    // Arrange: a certified follow asked at 0 ms.
    let clock = HandSetClock::starting_at_zero();
    let (mut gateway, mut outputs) = GatewayLink::new(clock.clone(), NegativeControls::none());
    let mut connection = connect(&mut gateway);
    follow_after_three(&mut gateway, &mut connection);
    drain(&mut outputs);

    // Act: every second the daemon ends the attempt `continue` in one packet,
    // and the gateway asks again at once.
    let mut before_the_limit = Vec::new();
    for second in 1..OPEN_LIMIT_MS / 1_000 {
        clock.set(second * 1_000);
        router_unreachable(&mut connection);
        step(&mut gateway, &mut connection);
        before_the_limit.extend(drain(&mut outputs));
    }
    clock.set(OPEN_LIMIT_MS);
    gateway.turn(connection.number, &mut connection.transport, false);
    let at_the_limit = drain(&mut outputs);

    // Assert: 30 asks, none silent, and the follow fails at 30 s from its first ask.
    assert_eq!(connection.follow_asks().len() as u64, OPEN_LIMIT_MS / 1_000);
    assert!(!opening_failed(&before_the_limit), "{before_the_limit:?}");
    assert!(!attempt_silent(&before_the_limit), "{before_the_limit:?}");
    assert!(opening_failed(&at_the_limit), "{at_the_limit:?}");
}

#[test]
fn a_packet_while_the_next_attempt_waits_to_be_asked_does_not_confirm_it() {
    // Arrange: a certified follow asked at 0 ms; at 1 s the daemon ends it
    // `continue` while the far end allows no new stream, so the next attempt
    // cannot be asked yet.
    let clock = HandSetClock::starting_at_zero();
    let (mut gateway, mut outputs) = GatewayLink::new(clock.clone(), NegativeControls::none());
    let mut connection = connect(&mut gateway);
    follow_after_three(&mut gateway, &mut connection);
    connection.transport.limit_peer_streams(Some(0));
    clock.set(1_000);
    router_unreachable(&mut connection);
    step(&mut gateway, &mut connection);
    let asked_while_deferred = connection.follow_asks().len();

    // Act: a packet arrives while the attempt waits; then a stream frees, the
    // attempt is asked, and the far end goes quiet.
    bare_packet(&mut gateway, &mut connection);
    connection.transport.limit_peer_streams(None);
    gateway.turn(connection.number, &mut connection.transport, false);
    let asked_after = connection.follow_asks().len();
    drain(&mut outputs);
    clock.set(1_000 + ATTEMPT_LIMIT_MS - 1);
    gateway.turn(connection.number, &mut connection.transport, false);
    let just_short = drain(&mut outputs);
    clock.set(1_000 + ATTEMPT_LIMIT_MS);
    gateway.turn(connection.number, &mut connection.transport, false);
    gateway.turn(connection.number, &mut connection.transport, false);
    let at_the_limit = drain(&mut outputs);

    // Assert: the waiting attempt was not confirmed by that packet, so the
    // asked attempt is silent 5 s on, and the connection is let go.
    assert_eq!((asked_while_deferred, asked_after), (1, 2));
    assert!(!attempt_silent(&just_short), "{just_short:?}");
    assert!(attempt_silent(&at_the_limit), "{at_the_limit:?}");
    assert!(connection_lost(&at_the_limit), "{at_the_limit:?}");
}

#[test]
fn a_reset_read_on_the_wake_that_resumes_the_follow_loses_the_connection_in_that_turn() {
    // Arrange: a certified follow asked at 0 ms; the screen stops reading it,
    // and the daemon resets its stream with no ending, which a packet brings
    // while the follow is not being read. The clock stays at 0 ms throughout.
    let (mut gateway, mut outputs) =
        GatewayLink::new(HandSetClock::starting_at_zero(), NegativeControls::none());
    let mut connection = connect(&mut gateway);
    follow_after_three(&mut gateway, &mut connection);
    gateway.push_command(GatewayCommand::PauseFollowReading);
    gateway.turn(connection.number, &mut connection.transport, false);
    let follow_stream = *connection.follow_asks().last().expect("a follow was asked");
    connection.transport.deliver(MuxFrame {
        stream_id: follow_stream,
        kind: KIND_RESET,
        bytes: Vec::new(),
    });
    bare_packet(&mut gateway, &mut connection);
    let while_paused = drain(&mut outputs);

    // Act: the screen reads again; its wake's turn reads the reset. No other
    // turn runs.
    gateway.push_command(GatewayCommand::ResumeFollowReading);
    gateway.turn(connection.number, &mut connection.transport, true);
    let after_the_wake = drain(&mut outputs);

    // Assert: unread while paused; the one woken turn let the connection go.
    assert!(!connection_lost(&while_paused), "{while_paused:?}");
    assert!(
        after_the_wake.contains(&GatewayOutput::ConnectionLost {
            connection: connection.number
        }),
        "{after_the_wake:?}"
    );
    assert_eq!(gateway.current_connection(), None);
    assert!(!gateway.has_commands_waiting());
}

#[test]
fn a_packet_after_the_ask_left_confirms_a_quiet_follow_past_both_limits() {
    // Arrange: a certified follow asked at 0 ms; its ask left with the turn.
    let clock = HandSetClock::starting_at_zero();
    let (mut gateway, mut outputs) = GatewayLink::new(clock.clone(), NegativeControls::none());
    let mut connection = connect(&mut gateway);
    follow_after_three(&mut gateway, &mut connection);
    drain(&mut outputs);

    // Act: the far end is heard, with no follow frame, then nothing for 30 s.
    bare_packet(&mut gateway, &mut connection);
    clock.set(ATTEMPT_LIMIT_MS);
    gateway.turn(connection.number, &mut connection.transport, false);
    clock.set(OPEN_LIMIT_MS);
    gateway.turn(connection.number, &mut connection.transport, false);
    gateway.turn(connection.number, &mut connection.transport, false);
    let quiet = drain(&mut outputs);

    // Assert: the follow stays open on the same connection.
    assert_eq!(connection.follow_asks().len(), 1);
    assert!(!attempt_silent(&quiet), "{quiet:?}");
    assert!(!opening_failed(&quiet), "{quiet:?}");
    assert!(!connection_lost(&quiet), "{quiet:?}");
}
