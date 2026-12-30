#![expect(clippy::disallowed_methods, reason = "T-0368")]
//! V6: what names an old connection, or belongs to a follow that was
//! replaced, never reaches what is shown; and a refused duplicate request
//! never changes what a retry asks for (R9, R17, R33; one live follow and
//! one closing). Same harness as `turmoil_link`: the real gateway and daemon
//! over Turmoil with a scripted Router.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agentstudio_link_core::FollowEffect;
use agentstudio_link_quiche::{
    DaemonCommand, DaemonHandle, GatewayCommand, GatewayHandle, GatewayOutput, GatewayOutputs,
    NegativeControls, SourceEvent, TokioLinkClock, UNREAD_UNIX_ORIGIN_MS,
};
use agentstudio_link_wire::{
    CURRENT_WIRE_VERSION, ConnectionNumber, EventNumber, FollowEnd, LinkFrame, LinkMessage,
    PageEnd, PageFailureReason, RequestId, RouterFrame, ScreenFocus, SwitchNumber,
    encode_link_frame,
};

use crate::turmoil_harness::{
    ScriptedRouter, collect_live, dial, frame, hello, next, page, page_frame, screen, session,
    simulation, start_daemon, wait_for_follow_after, wait_for_read, write_events,
};

fn encoded(connection: ConnectionNumber, message: LinkMessage) -> Vec<u8> {
    encode_link_frame(&LinkFrame {
        version: CURRENT_WIRE_VERSION,
        connection,
        message,
    })
    .unwrap()
}

fn item(fill: u8) -> RouterFrame {
    RouterFrame::new(vec![fill; 64]).unwrap()
}

fn whole(item_count: u32) -> PageEnd {
    PageEnd::Whole {
        as_of: 7,
        item_count,
    }
}

/// Dials, abandons the first connection and dials the second: returns both.
async fn second_connection(
    gateway: &GatewayHandle,
    outputs: &mut GatewayOutputs,
) -> (ConnectionNumber, ConnectionNumber) {
    let first = dial(gateway).await;
    hello(outputs).await;
    gateway.send(GatewayCommand::AbandonConnection);
    assert!(
        next(outputs, Duration::from_secs(5), |output| {
            matches!(output, GatewayOutput::ConnectionLost { connection } if *connection == first)
                .then_some(())
        })
        .await
        .is_some()
    );
    let second = dial(gateway).await;
    hello(outputs).await;
    (first, second)
}

fn live(daemon: &DaemonHandle, name: &str, event: u64) {
    daemon.send(DaemonCommand::Live {
        session: session(name),
        event: SourceEvent {
            event: EventNumber(event),
            frame: frame(event),
        },
    });
}

/// On the second connection, a page holds one 300,000 B item of its own,
/// so 228,384 B of its room are left; then an individually legal
/// 300,000 B item naming the first connection arrives, larger than that
/// room. It is dropped by its tag, never fails the page, and the page's own
/// ending and clean finish show it with its own item alone.
#[test]
fn turmoil_fences_a_stale_item_larger_than_the_room_left_never_fails_the_page() {
    let mut sim = simulation();
    let router = Arc::new(Mutex::new(ScriptedRouter {
        silent_reads: BTreeMap::from([("raw".to_owned(), u32::MAX)]),
        ..ScriptedRouter::default()
    }));
    let daemon = start_daemon(&mut sim, router.clone());
    sim.client("gateway", async move {
        let (gateway, mut outputs) = GatewayHandle::new(
            Arc::new(TokioLinkClock::starting_now(UNREAD_UNIX_ORIGIN_MS)),
            NegativeControls::none(),
        );
        let (first, second) = second_connection(&gateway, &mut outputs).await;
        let stale_before = gateway.stats().stale_frames_dropped;
        gateway.send(GatewayCommand::RequestPage(page(1, "raw")));
        wait_for_read(&router, RequestId(1)).await;
        let own = RouterFrame::new(vec![1; 300_000]).unwrap();
        let mut bytes = encoded(second, LinkMessage::PageItem(own.clone()));
        bytes.extend(encoded(
            first,
            LinkMessage::PageItem(RouterFrame::new(vec![9; 300_000]).unwrap()),
        ));
        bytes.extend(encoded(second, LinkMessage::PageEnd(whole(1))));
        daemon.send(DaemonCommand::RawPageBytes {
            request: RequestId(1),
            bytes,
            fin: true,
        });
        let outcome = next(
            &mut outputs,
            Duration::from_secs(10),
            |output| match output {
                GatewayOutput::PagePublished { request, page, .. } if *request == RequestId(1) => {
                    Some(Ok(page.items.clone()))
                }
                GatewayOutput::PageEnded { request, end } if *request == RequestId(1) => {
                    Some(Err(end.clone()))
                }
                _ => None,
            },
        )
        .await;
        assert_eq!(
            outcome,
            Some(Ok(vec![own])),
            "the stale item is dropped and the page is shown with its own item"
        );
        assert_eq!(gateway.stats().stale_frames_dropped - stale_before, 1);
        Ok(())
    });
    sim.run().unwrap();
}

/// On the second connection, a page stream carries an item and an ending
/// that name the first connection: each is dropped and counted before it
/// can join the page. The page is shown with only its own item; a page
/// whose only ending names the old connection is never shown.
#[test]
fn turmoil_fences_page_frames_naming_an_old_connection_never_join_the_page() {
    let mut sim = simulation();
    let router = Arc::new(Mutex::new(ScriptedRouter {
        silent_reads: BTreeMap::from([("raw".to_owned(), u32::MAX)]),
        ..ScriptedRouter::default()
    }));
    let daemon = start_daemon(&mut sim, router.clone());
    sim.client("gateway", async move {
        let (gateway, mut outputs) = GatewayHandle::new(
            Arc::new(TokioLinkClock::starting_now(UNREAD_UNIX_ORIGIN_MS)),
            NegativeControls::none(),
        );
        let (first, second) = second_connection(&gateway, &mut outputs).await;
        let stale_before = gateway.stats().stale_frames_dropped;

        gateway.send(GatewayCommand::RequestPage(page(1, "raw")));
        wait_for_read(&router, RequestId(1)).await;
        let mut bytes = encoded(first, LinkMessage::PageItem(item(9)));
        bytes.extend(encoded(second, LinkMessage::PageItem(item(1))));
        bytes.extend(encoded(second, LinkMessage::PageEnd(whole(1))));
        daemon.send(DaemonCommand::RawPageBytes {
            request: RequestId(1),
            bytes,
            fin: true,
        });
        let page_one = next(
            &mut outputs,
            Duration::from_secs(5),
            |output| match output {
                GatewayOutput::PagePublished { request, page, .. } if *request == RequestId(1) => {
                    Some(page.items.clone())
                }
                _ => None,
            },
        )
        .await
        .expect("the page is shown with its own item");
        assert_eq!(
            page_one,
            vec![item(1)],
            "the old connection's item is not in it"
        );
        assert_eq!(gateway.stats().stale_frames_dropped - stale_before, 1);

        gateway.send(GatewayCommand::RequestPage(page(2, "raw")));
        wait_for_read(&router, RequestId(2)).await;
        let mut bytes = encoded(second, LinkMessage::PageItem(item(2)));
        bytes.extend(encoded(first, LinkMessage::PageEnd(whole(1))));
        daemon.send(DaemonCommand::RawPageBytes {
            request: RequestId(2),
            bytes,
            fin: true,
        });
        let ended = next(
            &mut outputs,
            Duration::from_secs(5),
            |output| match output {
                GatewayOutput::PageEnded { request, end } if *request == RequestId(2) => {
                    Some(end.clone())
                }
                _ => None,
            },
        )
        .await;
        assert_eq!(
            ended,
            Some(PageEnd::Failed {
                reason: PageFailureReason::BadFrame
            }),
            "an ending naming the old connection does not end the page"
        );
        assert_eq!(gateway.stats().stale_frames_dropped - stale_before, 2);
        assert_eq!(gateway.stats().publications.get(&RequestId(2)), None);
        Ok(())
    });
    sim.run().unwrap();
}

/// On the second connection, the follow's only ending names the first
/// connection and the stream then finishes: the ending is dropped and
/// counted, never shown, and the bare finish is a lost connection (R17).
#[test]
fn turmoil_fences_a_follow_ending_naming_an_old_connection_leaves_a_lost_connection() {
    let mut sim = simulation();
    let router = Arc::new(Mutex::new(ScriptedRouter::default()));
    let daemon = start_daemon(&mut sim, router.clone());
    sim.client("gateway", async move {
        let (gateway, mut outputs) = GatewayHandle::new(
            Arc::new(TokioLinkClock::starting_now(UNREAD_UNIX_ORIGIN_MS)),
            NegativeControls::none(),
        );
        let (first, second) = second_connection(&gateway, &mut outputs).await;
        gateway.send(GatewayCommand::OpenFollow {
            session: session("a"),
            after: EventNumber(0),
            focus: screen(),
        });
        wait_for_follow_after(&router, 0, 1).await;
        write_events(&router, &daemon, 1..=3, true);
        let mut handed = Vec::new();
        collect_live(&mut outputs, &mut handed, 3).await;
        let stale_before = gateway.stats().stale_frames_dropped;
        daemon.send(DaemonCommand::FollowEndNamingConnection {
            session: session("a"),
            connection: first,
            end: FollowEnd::Continue,
        });
        let outcome = next(
            &mut outputs,
            Duration::from_secs(5),
            |output| match output {
                GatewayOutput::FollowEnded(end) => Some(Err(*end)),
                GatewayOutput::ConnectionLost { connection } => Some(Ok(*connection)),
                _ => None,
            },
        )
        .await;
        assert_eq!(
            outcome,
            Some(Ok(second)),
            "the stale ending is not shown; the bare finish loses the connection"
        );
        assert_eq!(gateway.stats().stale_frames_dropped - stale_before, 1);
        Ok(())
    });
    sim.run().unwrap();
}

/// What the gateway shows after it replaces its follow: live events, and
/// any follow effect other than the openings it expects.
async fn shown_until(outputs: &mut GatewayOutputs, through: u64) -> (Vec<u64>, Vec<FollowEffect>) {
    let mut events = Vec::new();
    let mut effects = Vec::new();
    while events.last().copied().unwrap_or(0) < through {
        let output = next(outputs, Duration::from_secs(5), |output| match output {
            GatewayOutput::LiveEvent { event, .. } => Some(Ok(event.0)),
            GatewayOutput::Follow(effect) => Some(Err(*effect)),
            _ => None,
        })
        .await
        .unwrap_or_else(|| panic!("events up to {through} arrive: {events:?}, {effects:?}"));
        match output {
            Ok(event) => events.push(event),
            Err(FollowEffect::OpenAttempt(_)) => {}
            Err(effect) => effects.push(effect),
        }
    }
    (events, effects)
}

/// A follow replaced while the old one's live events are still on their
/// way, first by another session's follow, then by a newer follow of the
/// same session: the old stream's events never reach the new follow, never
/// drive its frame count (no re-read), and the daemon keeps one lane.
#[test]
fn turmoil_fences_a_replaced_follows_traffic_never_reaches_the_new_follow() {
    let mut sim = simulation();
    let router = Arc::new(Mutex::new(ScriptedRouter::default()));
    let daemon = start_daemon(&mut sim, router.clone());
    sim.client("gateway", async move {
        let (gateway, mut outputs) = GatewayHandle::new(
            Arc::new(TokioLinkClock::starting_now(UNREAD_UNIX_ORIGIN_MS)),
            NegativeControls::none(),
        );
        dial(&gateway).await;
        hello(&mut outputs).await;
        gateway.send(GatewayCommand::OpenFollow {
            session: session("a"),
            after: EventNumber(0),
            focus: screen(),
        });
        wait_for_follow_after(&router, 0, 1).await;
        for event in 1..=3 {
            live(&daemon, "a", event);
        }
        let (events, effects) = shown_until(&mut outputs, 3).await;
        assert_eq!((events, effects), (vec![1, 2, 3], vec![]));

        // Another session's follow replaces it while a's events 4 to 6 are
        // already on their way on a's stream.
        let focus_b = ScreenFocus {
            switch_number: SwitchNumber(2),
            session: session("b"),
        };
        turmoil::hold("gateway", "daemon");
        gateway.send(GatewayCommand::OpenFollow {
            session: session("b"),
            after: EventNumber(100),
            focus: focus_b.clone(),
        });
        for event in 4..=6 {
            live(&daemon, "a", event);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        turmoil::release("gateway", "daemon");
        wait_for_follow_after(&router, 100, 1).await;
        for event in 101..=103 {
            live(&daemon, "b", event);
        }
        // a's lane is gone at the daemon: nothing more of a is sent.
        live(&daemon, "a", 7);
        let (events, effects) = shown_until(&mut outputs, 103).await;
        assert_eq!(events, vec![101, 102, 103], "only the new follow's events");
        assert_eq!(effects, vec![], "old frames never drove the new follow");

        // A newer follow of the same session replaces it the same way.
        turmoil::hold("gateway", "daemon");
        gateway.send(GatewayCommand::OpenFollow {
            session: session("b"),
            after: EventNumber(200),
            focus: focus_b,
        });
        live(&daemon, "b", 104);
        tokio::time::sleep(Duration::from_millis(200)).await;
        turmoil::release("gateway", "daemon");
        wait_for_follow_after(&router, 200, 1).await;
        for event in 201..=202 {
            live(&daemon, "b", event);
        }
        let (events, effects) = shown_until(&mut outputs, 202).await;
        assert_eq!(events, vec![201, 202], "only the newer follow's events");
        assert_eq!(effects, vec![]);
        Ok(())
    });
    sim.run().unwrap();
}

/// A duplicate request number with other parameters is refused and changes
/// nothing: after a reconnect the request is made again exactly as it was
/// first asked.
#[test]
fn turmoil_fences_a_refused_duplicate_never_changes_what_a_retry_asks_for() {
    let mut sim = simulation();
    let router = Arc::new(Mutex::new(ScriptedRouter::default()));
    start_daemon(&mut sim, router.clone());
    sim.client("gateway", async move {
        let (gateway, mut outputs) = GatewayHandle::new(
            Arc::new(TokioLinkClock::starting_now(UNREAD_UNIX_ORIGIN_MS)),
            NegativeControls::none(),
        );
        dial(&gateway).await;
        hello(&mut outputs).await;
        gateway.send(GatewayCommand::PausePageReading(RequestId(1)));
        gateway.send(GatewayCommand::RequestPage(page(1, "a")));
        wait_for_read(&router, RequestId(1)).await;
        // The same number, another session: refused.
        gateway.send(GatewayCommand::RequestPage(page(1, "b")));
        tokio::time::sleep(Duration::from_millis(100)).await;
        gateway.send(GatewayCommand::AbandonConnection);
        assert!(
            next(&mut outputs, Duration::from_secs(5), |output| {
                matches!(output, GatewayOutput::ConnectionLost { .. }).then_some(())
            })
            .await
            .is_some()
        );
        gateway.send(GatewayCommand::ResumePageReading(RequestId(1)));
        let second = dial(&gateway).await;
        let published = next(
            &mut outputs,
            Duration::from_secs(10),
            |output| match output {
                GatewayOutput::PagePublished {
                    request,
                    connection,
                    page,
                } if *request == RequestId(1) => Some((*connection, page.items.clone())),
                _ => None,
            },
        )
        .await
        .expect("the request is made again and answered");
        assert_eq!(published.0, second);
        let expected: Vec<RouterFrame> = (0..3).map(|index| page_frame(1, index, None)).collect();
        assert_eq!(published.1, expected);
        let sessions: Vec<String> = router
            .lock()
            .unwrap()
            .read_sessions
            .iter()
            .filter(|(request, _)| *request == RequestId(1))
            .map(|(_, session)| session.clone())
            .collect();
        assert_eq!(
            sessions,
            vec!["a".to_owned(), "a".to_owned()],
            "the retry names the session first asked, never the duplicate's"
        );
        Ok(())
    });
    sim.run().unwrap();
}
