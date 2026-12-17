//! V9 (gw/DEL-04) on stock tokio-quiche over the slowed path (256 KiB/s, 150 ms
//! round trip), read in the daemon's own record of what it offered after it
//! applied a switch, per page request: a switch while the old session's page
//! is half sent, a switch named only by the new page's request, the new
//! session's live text against the rest of the old page, two switches in
//! quick succession with late switches after them, a background fetch of
//! another tab's first page, and the wrong build that ranks each stream once,
//! when it opens.
//!
//! The control stream's switch can arrive before the page request on its
//! own stream. The scripted source answers when the request arrives. Allow
//! at most one old-page piece between the switch and the first new-page
//! offer, then no old-page bytes through the last new-page offer. Every step
//! waits on an event (a piece taken, a read started, a page shown).

use agentstudio_link_quiche::{
    DaemonCommand, GatewayCommand, GatewayOutput, HistoryWrite, NegativeControls, SourceEvent,
    WindowProfile,
};
use agentstudio_link_wire::wire_limits::OFFER_PIECE_BYTES;
use agentstudio_link_wire::{EventNumber, RequestId};

use crate::shaped_relay::PHONE_PATH;
use crate::socket_harness::{
    LinkPair, ScriptedSessions, assert_memory, focus, item, newest_page, session,
};

/// History bytes of `requests`' pages among `writes`.
fn bytes_of(writes: &[HistoryWrite], requests: &[RequestId]) -> usize {
    writes
        .iter()
        .filter(|write| {
            write
                .request
                .is_some_and(|request| requests.contains(&request))
        })
        .map(|write| write.bytes)
        .sum()
}

/// What the daemon offered after it applied its last switch, read for the
/// new session's page and the old pages it should go ahead of.
#[derive(Debug)]
struct SwitchRecord {
    /// Old-page bytes the transport took before the switch was asked for.
    old_before_switch: u64,
    /// Old-page bytes offered after the switch but before the new page's first offer.
    old_before_new_started: usize,
    /// Old-page bytes interleaved between the new page's first and last offers.
    old_ahead_of_new: usize,
    /// Old-page bytes still waiting after the new page's last offer.
    old_after_new: usize,
    new_bytes: usize,
    unrecorded: u64,
    applied_switch: Option<u64>,
}

impl SwitchRecord {
    fn read(pair: &LinkPair, new: RequestId, old: &[RequestId], old_before_switch: u64) -> Self {
        let stats = pair.daemon.stats();
        let order = stats.offered_order.as_slice();
        let first = order.iter().position(|write| write.request == Some(new));
        let last = order.iter().rposition(|write| write.request == Some(new));
        let (before, ahead, after) = match (first, last) {
            (Some(first), Some(last)) => (&order[..first], &order[first..last], &order[last + 1..]),
            _ => (order, &order[..0], &order[..0]),
        };
        Self {
            old_before_switch,
            old_before_new_started: bytes_of(before, old),
            old_ahead_of_new: bytes_of(ahead, old),
            old_after_new: bytes_of(after, old),
            new_bytes: bytes_of(order, &[new]),
            unrecorded: stats.history_writes_unrecorded,
            applied_switch: stats.applied_switch,
        }
    }

    /// V9 case 4 uses the same complete record for the product and wrong build.
    /// The old page must be in flight before the switch and resume after the
    /// new page. Only the interval before the first new offer allows one piece.
    fn new_session_went_first(&self) -> bool {
        self.old_before_switch > 0
            && self.new_bytes > 0
            && self.old_after_new > 0
            && self.unrecorded == 0
            && self.old_before_new_started <= OFFER_PIECE_BYTES
            && self.old_ahead_of_new == 0
    }
}

async fn slowed_pair(source: ScriptedSessions, daemon_controls: NegativeControls) -> LinkPair {
    let mut pair = LinkPair::start_on(
        source,
        WindowProfile::Narrow,
        NegativeControls::none(),
        daemon_controls,
        Some(Some(PHONE_PATH)),
    )
    .await;
    pair.hello_accepted().await;
    pair
}

fn taken(pair: &LinkPair, request: u64) -> u64 {
    pair.daemon
        .stats()
        .history_bytes_accepted
        .get(&RequestId(request))
        .copied()
        .unwrap_or(0)
}

/// Asks session a's newest page on the screen (switch 1) and waits until the
/// transport took a piece of it; returns what it took.
async fn old_page_in_flight(pair: &LinkPair) -> u64 {
    pair.send(GatewayCommand::RequestPage(newest_page(
        1,
        "a",
        &focus(1, "a"),
    )));
    pair.reads_started(&[RequestId(1)]).await;
    pair.wait_until("a piece of a's page was taken", |pair| {
        taken(pair, 1) >= OFFER_PIECE_BYTES as u64
    })
    .await;
    taken(pair, 1)
}

/// Reads the gateway's outputs until each of `requests` was shown; returns
/// the order they were shown in, then waits until the daemon finished each.
async fn shown_in_order(pair: &mut LinkPair, requests: &[u64]) -> Vec<u64> {
    let mut order = Vec::new();
    while !requests.iter().all(|request| order.contains(request)) {
        let shown = pair
            .expect(|output| match output {
                GatewayOutput::PagePublished { request, .. } => Some(request.0),
                _ => None,
            })
            .await
            .expect("every page is shown");
        if requests.contains(&shown) {
            order.push(shown);
        }
    }
    pair.wait_until("the daemon finished every page", |pair| {
        let finishes = pair.daemon.stats().page_finishes;
        requests.iter().all(|request| {
            finishes
                .iter()
                .any(|finish| finish.request == RequestId(*request))
        })
    })
    .await;
    order
}

/// Session a's 500 KB page is half sent when the screen switches to b,
/// whose 30 KB page's request names the switch; the switch message follows
/// unless `named_by_request_only`.
async fn switch_while_half_sent(
    daemon_controls: NegativeControls,
    named_by_request_only: bool,
) -> (SwitchRecord, Vec<u64>) {
    let source = ScriptedSessions::default()
        .with_page("a", vec![100_000; 5])
        .with_page("b", vec![10_000; 3]);
    let mut pair = slowed_pair(source, daemon_controls).await;
    let before = old_page_in_flight(&pair).await;
    pair.send(GatewayCommand::RequestPage(newest_page(
        2,
        "b",
        &focus(2, "b"),
    )));
    if !named_by_request_only {
        pair.send(GatewayCommand::Switch(focus(2, "b")));
    }
    let shown = shown_in_order(&mut pair, &[1, 2]).await;
    let record = SwitchRecord::read(&pair, RequestId(2), &[RequestId(1)], before);
    println!(
        "switch while half sent ({daemon_controls:?}, named by request only: \
         {named_by_request_only}): shown {shown:?}; {record:?}"
    );
    assert_memory(&pair);
    (record, shown)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v9_after_a_switch_the_new_page_goes_ahead_of_every_remaining_byte_of_the_old_one() {
    // Act
    let (record, shown) = switch_while_half_sent(NegativeControls::none(), false).await;

    // Assert
    assert!(record.new_session_went_first(), "{record:?}");
    assert_eq!(record.applied_switch, Some(2));
    assert_eq!(shown, [2, 1], "the new session's page is shown first");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v9_the_new_pages_request_alone_applies_the_switch_before_any_switch_message() {
    // Act: no switch message is ever sent; the request names the screen.
    let (record, shown) = switch_while_half_sent(NegativeControls::none(), true).await;

    // Assert
    assert_eq!(record.applied_switch, Some(2));
    assert!(record.new_session_went_first(), "{record:?}");
    assert_eq!(shown, [2, 1]);
}

/// V9 case 7: the build that ranks each stream once, when it opens, keeps the
/// old page on the screen's rank after the switch, and fails the same oracle.
#[cfg(feature = "test-support")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v9_the_build_that_ranks_streams_once_at_open_fails_the_same_oracle() {
    // Arrange
    let ranked_once = NegativeControls {
        rank_streams_once_at_open: true,
        ..NegativeControls::none()
    };

    // Act
    let (record, _shown) = switch_while_half_sent(ranked_once, false).await;

    // Assert
    assert!(!record.new_session_went_first(), "{record:?}");
    assert!(
        record.old_ahead_of_new > 0,
        "old-page bytes went ahead of the new session: {record:?}"
    );
    assert_eq!(
        record.applied_switch,
        Some(2),
        "the switch itself was applied"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v9_after_a_switch_the_new_sessions_live_text_arrives_before_the_old_page_finishes() {
    // Arrange
    let source = ScriptedSessions::default().with_page("a", vec![100_000; 5]);
    let mut pair = slowed_pair(source, NegativeControls::none()).await;
    old_page_in_flight(&pair).await;

    // Act: the screen switches to b and follows it; b's agent writes.
    pair.send(GatewayCommand::Switch(focus(2, "b")));
    pair.send(GatewayCommand::OpenFollow {
        session: session("b"),
        after: EventNumber(0),
        focus: focus(2, "b"),
    });
    pair.follow_open().await;
    pair.daemon.send(DaemonCommand::Live {
        session: session("b"),
        event: SourceEvent {
            event: EventNumber(1),
            frame: item(1, 200),
        },
    });
    let first = pair
        .expect(|output| match output {
            GatewayOutput::LiveEvent { event, .. } => Some(format!("live {}", event.0)),
            GatewayOutput::PagePublished { request, .. } => Some(format!("page {}", request.0)),
            _ => None,
        })
        .await;

    // Assert
    assert_eq!(
        first.as_deref(),
        Some("live 1"),
        "b's text ahead of a's page"
    );
    assert!(
        pair.daemon
            .stats()
            .page_finishes
            .iter()
            .all(|finish| finish.request != RequestId(1)),
        "a's page was still being sent when b's text arrived"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v9_two_quick_switches_end_on_the_last_and_late_switches_change_nothing() {
    // Arrange
    let source = ScriptedSessions::default()
        .with_page("a", vec![100_000; 5])
        .with_page("b", vec![50_000; 2])
        .with_page("c", vec![10_000; 3]);
    let mut pair = slowed_pair(source, NegativeControls::none()).await;
    let before = old_page_in_flight(&pair).await;

    // Act: a to b to c at once, then b's switch and a request naming it,
    // both late and out of order.
    pair.send(GatewayCommand::RequestPage(newest_page(
        2,
        "b",
        &focus(2, "b"),
    )));
    pair.send(GatewayCommand::RequestPage(newest_page(
        3,
        "c",
        &focus(3, "c"),
    )));
    pair.send(GatewayCommand::Switch(focus(3, "c")));
    pair.send(GatewayCommand::Switch(focus(2, "b")));
    pair.send(GatewayCommand::RequestPage(newest_page(
        4,
        "b",
        &focus(2, "b"),
    )));
    let shown = shown_in_order(&mut pair, &[1, 2, 3, 4]).await;
    let skipped = [RequestId(2), RequestId(4)];
    let record = SwitchRecord::read(
        &pair,
        RequestId(3),
        &[RequestId(1), RequestId(2), RequestId(4)],
        before,
    );
    let order = pair.daemon.stats().offered_order;
    let last_c = order
        .iter()
        .rposition(|write| write.request == Some(RequestId(3)));
    let skipped_after_c = last_c.map_or(0, |last| bytes_of(&order[last + 1..], &skipped));
    println!(
        "two quick switches: shown {shown:?}; {record:?}; skipped b after c: {skipped_after_c}"
    );

    // Assert
    assert_eq!(record.applied_switch, Some(3), "the daemon ends on c");
    assert!(record.new_session_went_first(), "{record:?}");
    assert!(
        skipped_after_c > 0,
        "the skipped session must still have bytes waiting after c"
    );
    assert_eq!(shown.first(), Some(&3), "c is shown first");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v9_a_background_fetch_of_another_tabs_first_page_is_sent_behind_the_screen() {
    // Arrange: a's 60 KB page fits its stream window, so only the path, which
    // holds every stream alike, ever holds it back.
    let source = ScriptedSessions::default()
        .with_page("a", vec![20_000; 3])
        .with_page("b", vec![10_000; 3]);
    let mut pair = slowed_pair(source, NegativeControls::none()).await;
    old_page_in_flight(&pair).await;

    // Act: the screen stays on a and fetches b's first page in the background.
    pair.send(GatewayCommand::RequestPage(newest_page(
        2,
        "b",
        &focus(1, "a"),
    )));
    pair.reads_started(&[RequestId(2)]).await;
    let a_still_sending = pair
        .daemon
        .stats()
        .page_finishes
        .iter()
        .all(|finish| finish.request != RequestId(1));
    let shown = shown_in_order(&mut pair, &[1, 2]).await;
    let stats = pair.daemon.stats();
    let last_a = stats
        .offered_order
        .iter()
        .rposition(|write| write.request == Some(RequestId(1)));
    let b_ahead_of_a = last_a.map_or(0, |last| {
        bytes_of(&stats.offered_order[..last], &[RequestId(2)])
    });
    println!("background fetch: shown {shown:?}; b bytes ahead of a's last: {b_ahead_of_a}");

    // Assert
    assert!(
        a_still_sending,
        "b was ready while a's page was still being sent"
    );
    assert_eq!(
        stats.applied_switch,
        Some(1),
        "the background fetch took no switch"
    );
    assert_eq!(b_ahead_of_a, 0, "nothing of b went ahead of a");
    assert_eq!(stats.history_writes_unrecorded, 0);
    assert_eq!(shown, [1, 2]);
}
