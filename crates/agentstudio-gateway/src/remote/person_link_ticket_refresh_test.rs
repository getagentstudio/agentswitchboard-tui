//! The refresh is due a bounded lead before expiry, on the gateway's own clock: nothing is
//! asked for until the clock reaches it, then Central's new ticket is presented; an asked-for
//! refresh presents one at once.

use agentstudio_link_quiche::ManualLinkClock;

use super::*;
use crate::remote::central_person_link::tests::{
    AfterReply, FakePersonCentral, MACHINE, answers, bounded,
};

const START_MS: u64 = 1_796_691_000_000;

#[test]
fn the_refresh_is_due_a_quarter_of_what_is_left_before_expiry_but_never_more_than_thirty_seconds() {
    assert_eq!(refresh_due_unix_ms(0, 300_000), 270_000);
    assert_eq!(refresh_due_unix_ms(0, 40_000), 30_000);
    assert_eq!(refresh_due_unix_ms(500, 500), 500);
    assert_eq!(refresh_due_unix_ms(900, 500), 500);
}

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
    let client = Arc::new(CentralPersonLinkClient::new(
        central.settings(),
        Arc::new(clock.clone()),
    ));
    let (ask, asked) = mpsc::unbounded_channel();
    let (presented, mut seen) = mpsc::unbounded_channel();
    let refreshing = tokio::spawn(keep_ticket_fresh(
        client,
        Arc::new(clock.clone()),
        TicketScope {
            machine_id: MACHINE.parse().unwrap(),
            workspace_ids: None,
        },
        START_MS + 300_000,
        asked,
        move |ticket: WorkspaceTicketBytes| {
            let _ = presented.send(ticket);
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
    ask.send(()).unwrap();
    let asked_for = bounded("the asked-for refresh", seen.recv()).await.unwrap();
    refreshing.abort();

    // Assert
    assert_eq!(calls_before_due, 0);
    assert_eq!(on_time.as_bytes(), b"ticket-1");
    assert_eq!(asked_for.as_bytes(), b"ticket-2");
    assert_eq!(central.calls().len(), 2);
}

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
    let client = Arc::new(CentralPersonLinkClient::new(
        central.settings(),
        Arc::new(clock.clone()),
    ));
    let (_ask, asked) = mpsc::unbounded_channel();
    let (presented, mut seen) = mpsc::unbounded_channel();
    let refreshing = tokio::spawn(keep_ticket_fresh(
        client,
        Arc::new(clock.clone()),
        TicketScope {
            machine_id: MACHINE.parse().unwrap(),
            workspace_ids: None,
        },
        START_MS - 1,
        asked,
        move |ticket: WorkspaceTicketBytes| {
            let _ = presented.send(ticket);
        },
    ));

    // Act: the first ask is due at once; then, with the manual clock standing still, the
    // guard gives a hot loop time to ask again; then the clock moves by the retry delay.
    let first = bounded("the first refresh", seen.recv()).await.unwrap();
    let guard = agentstudio_link_quiche::TokioLinkClock::starting_now(
        agentstudio_link_quiche::UNREAD_UNIX_ORIGIN_MS,
    );
    let quiet = guard.sleep_until(guard.now().after(Duration::from_millis(500)));
    let while_still = tokio::select! {
        again = seen.recv() => again,
        () = quiet => None,
    };
    let calls_while_still = central.calls().len();
    clock.advance(RETRY_AFTER);
    let after_delay = bounded("the refresh after the delay", seen.recv())
        .await
        .unwrap();
    refreshing.abort();

    // Assert
    assert_eq!(first.as_bytes(), b"ticket-1");
    assert!(while_still.is_none(), "asked again with the clock still");
    assert_eq!(calls_while_still, 1);
    assert_eq!(after_delay.as_bytes(), b"ticket-2");
}
