//! The refresh is due a bounded lead before expiry, on the gateway's own clock: nothing is
//! asked for until the clock reaches it, then Central's new ticket is presented; an asked-for
//! refresh presents one at once.

#[cfg(feature = "staged-authority")]
use agentstudio_link_quiche::ManualLinkClock;

use super::*;
#[cfg(feature = "staged-authority")]
use crate::remote::central_person_link::tests::{
    AfterReply, FakePersonCentral, MACHINE, answers, bounded,
};
#[cfg(feature = "staged-authority")]
use agentstudio_gateway_core::remote::person_link_ticket_refresh::{RenewalEvent, RenewalLink};
#[cfg(feature = "staged-authority")]
use std::time::Duration;
#[cfg(feature = "staged-authority")]
use {agentstudio_link_wire::WorkspaceTicketBytes, std::sync::Arc, tokio::sync::mpsc};

const START_MS: u64 = 1_796_691_000_000;

#[test]
fn the_refresh_is_due_a_quarter_of_what_is_left_before_expiry_but_never_more_than_thirty_seconds() {
    assert_eq!(refresh_due_unix_ms(0, 300_000), 270_000);
    assert_eq!(refresh_due_unix_ms(0, 40_000), 30_000);
    assert_eq!(refresh_due_unix_ms(500, 500), 500);
    assert_eq!(refresh_due_unix_ms(900, 500), 500);
}

const RETRY_AFTER_MS: u64 = 5_000;

#[test]
fn after_a_normal_ticket_the_next_ask_is_due_thirty_seconds_before_its_expiry() {
    // Arrange: a five-minute ticket.
    let expires_at_ms = START_MS + 300_000;

    // Act
    let due = next_refresh_due_unix_ms(START_MS, expires_at_ms);

    // Assert
    assert_eq!(due, START_MS + 270_000);
}

#[test]
fn after_a_short_ticket_the_next_ask_is_due_a_quarter_of_what_is_left_before_its_expiry() {
    // Arrange: a 40 s ticket (lead 10 s) and a 4 ms ticket (lead 1 ms).
    let forty_seconds = START_MS + 40_000;
    let four_millis = START_MS + 4;

    // Act
    let due_forty_seconds = next_refresh_due_unix_ms(START_MS, forty_seconds);
    let due_four_millis = next_refresh_due_unix_ms(START_MS, four_millis);

    // Assert
    assert_eq!(due_forty_seconds, START_MS + 30_000);
    assert_eq!(due_four_millis, START_MS + 3);
}

#[test]
fn a_ticket_that_expires_exactly_now_waits_the_retry_delay() {
    // Act
    let due = next_refresh_due_unix_ms(START_MS, START_MS);

    // Assert: never `START_MS` itself, which would ask again at once.
    assert_eq!(due, START_MS + RETRY_AFTER_MS);
}

#[test]
fn a_ticket_already_expired_on_this_clock_waits_the_retry_delay() {
    // Arrange: this Mac's clock a minute ahead of Central's.
    let expires_at_ms = START_MS - 60_000;

    // Act
    let due = next_refresh_due_unix_ms(START_MS, expires_at_ms);

    // Assert: never the past expiry, which would ask again at once.
    assert_eq!(due, START_MS + RETRY_AFTER_MS);
}

#[cfg(feature = "staged-authority")]
#[tokio::test]
async fn a_fresh_ticket_is_presented_when_its_refresh_comes_due_and_again_when_asked_for() {
    // Arrange: the first ticket expires 300 s from the start, so its refresh is due at 270 s.
    let clock = ManualLinkClock::at_unix_ms(START_MS);
    let central = FakePersonCentral::start(
        answers(START_MS + 600_000, None),
        Some(crate::remote::central_person_link::LINK_SUBPROTOCOL),
        AfterReply::KeepOpen,
    )
    .await;
    let client = Arc::new(crate::desktop_central_transport::desktop_client(
        central.settings(),
        Arc::new(clock.clone()),
    ));
    let (ask, asked) = mpsc::channel(1);
    let (presented, mut seen) = mpsc::channel(64);
    let (answers, events) = mpsc::unbounded_channel();
    let refreshing = tokio::spawn(keep_ticket_fresh(
        client,
        std::sync::Arc::new(crate::desktop_diagnostics::StderrDiagnosticSink),
        Arc::new(clock.clone()),
        TicketScope {
            machine_id: MACHINE.parse().unwrap(),
            workspace_ids: None,
        },
        START_MS + 300_000,
        asked,
        RenewalLink {
            reloads: None,
            events,
            present: Box::new(move |ticket: WorkspaceTicketBytes| {
                let _ = presented.try_send(ticket);
                answers.send(RenewalEvent::Answer(Ok(()))).unwrap();
            }),
        },
    ));
    tokio::task::yield_now().await;

    // Act 1: one millisecond short of due, then due.
    clock.advance(Duration::from_millis(269_999));
    tokio::task::yield_now().await;
    let calls_before_due = central.calls().len();
    clock.advance(Duration::from_millis(1));
    let on_time = bounded("the due refresh", seen.recv()).await.unwrap();

    // Act 2: an asked-for refresh, with the clock standing still.
    ask.try_send(()).unwrap();
    let asked_for = bounded("the asked-for refresh", seen.recv()).await.unwrap();
    refreshing.abort();

    // Assert
    assert_eq!(calls_before_due, 0);
    assert_eq!(on_time.as_bytes(), b"ticket-1");
    assert_eq!(asked_for.as_bytes(), b"ticket-2");
    assert_eq!(central.calls().len(), 2);
}

#[cfg(feature = "staged-authority")]
#[tokio::test]
async fn a_ticket_that_is_already_due_waits_the_retry_delay_instead_of_asking_again_at_once() {
    // Arrange: Central's tickets expire before this clock's now (this Mac's clock ahead of
    // Central's), so every fresh ticket is already due.
    let clock = ManualLinkClock::at_unix_ms(START_MS);
    let central = FakePersonCentral::start(
        answers(START_MS - 1, None),
        Some(crate::remote::central_person_link::LINK_SUBPROTOCOL),
        AfterReply::KeepOpen,
    )
    .await;
    let client = Arc::new(crate::desktop_central_transport::desktop_client(
        central.settings(),
        Arc::new(clock.clone()),
    ));
    use agentstudio_gateway_core::ports::diagnostic_sink::{DiagnosticSink, GatewayDiagnostic};
    struct Expired(mpsc::UnboundedSender<()>);
    impl DiagnosticSink for Expired {
        fn emit(&self, event: GatewayDiagnostic) {
            assert!(
                matches!(event,GatewayDiagnostic::RefreshRefused(reason) if reason=="ticket already expired")
            );
            self.0.send(()).unwrap();
        }
    }
    let (reported, mut expired) = mpsc::unbounded_channel();
    let (_ask, asked) = mpsc::channel(1);
    let (presented, mut seen) = mpsc::channel(64);
    let (answers, events) = mpsc::unbounded_channel();
    let refreshing = tokio::spawn(keep_ticket_fresh(
        client,
        Arc::new(Expired(reported)),
        Arc::new(clock.clone()),
        TicketScope {
            machine_id: MACHINE.parse().unwrap(),
            workspace_ids: None,
        },
        START_MS - 1,
        asked,
        RenewalLink {
            reloads: None,
            events,
            present: Box::new(move |ticket: WorkspaceTicketBytes| {
                let _ = presented.try_send(ticket);
                answers.send(RenewalEvent::Answer(Ok(()))).unwrap();
            }),
        },
    ));

    // Act: the first ask is due at once; then the injected clock moves to one millisecond
    // short of the retry delay, and the loop gets its turns; then the last millisecond.
    bounded("first expired issuance", expired.recv())
        .await
        .unwrap();
    assert!(seen.try_recv().is_err());
    clock.advance(RETRY_AFTER - Duration::from_millis(1));
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    let short_of_delay = seen.try_recv();
    let calls_short_of_delay = central.calls().len();
    clock.advance(Duration::from_millis(1));
    bounded("second expired issuance", expired.recv())
        .await
        .unwrap();
    assert!(seen.try_recv().is_err());
    refreshing.abort();
    assert!(
        short_of_delay.is_err(),
        "asked again before the retry delay"
    );
    assert_eq!(calls_short_of_delay, 1);
    assert_eq!(central.calls().len(), 2);
}

#[cfg(feature = "staged-authority")]
#[tokio::test]
async fn reconnect_presents_a_new_ticket_without_advancing_to_ordinary_renewal() {
    let clock = ManualLinkClock::at_unix_ms(START_MS);
    let central = FakePersonCentral::start(
        answers(START_MS + 300_000, None),
        Some(crate::remote::central_person_link::LINK_SUBPROTOCOL),
        AfterReply::Close,
    )
    .await;
    let client = Arc::new(crate::desktop_central_transport::desktop_client(
        central.settings(),
        Arc::new(clock.clone()),
    ));
    let machine = MACHINE.parse().unwrap();
    let original = bounded(
        "original ticket",
        client.issue_machine_capability_ticket(machine, None),
    )
    .await
    .unwrap();
    let (_ask, asked) = mpsc::channel(1);
    let (presented, mut seen) = mpsc::unbounded_channel();
    let (answers, events) = mpsc::unbounded_channel();
    let worker = keep_ticket_fresh(
        client.clone(),
        Arc::new(crate::desktop_diagnostics::StderrDiagnosticSink),
        Arc::new(clock),
        TicketScope {
            machine_id: MACHINE.parse().unwrap(),
            workspace_ids: None,
        },
        original.expires_at_ms,
        asked,
        RenewalLink {
            reloads: None,
            events,
            present: Box::new(move |ticket| {
                presented.send(ticket).unwrap();
                answers.send(RenewalEvent::Answer(Ok(()))).unwrap();
            }),
        },
    );
    tokio::pin!(worker);
    assert!(futures_util::poll!(&mut worker).is_pending());
    assert!(seen.try_recv().is_err());
    bounded(
        "reconnect on directory read",
        client.list_person_sessions(None),
    )
    .await
    .unwrap();
    let fresh = bounded("present after reconnect", async {
        tokio::select! {
            ()=&mut worker=>panic!("worker ended"), ticket=seen.recv()=>ticket.unwrap(),
        }
    })
    .await;
    assert_eq!(fresh.as_bytes(), b"ticket-2");
    assert!(futures_util::poll!(&mut worker).is_pending());
    assert!(seen.try_recv().is_err());
    assert_eq!(central.calls().len(), 3);
}
