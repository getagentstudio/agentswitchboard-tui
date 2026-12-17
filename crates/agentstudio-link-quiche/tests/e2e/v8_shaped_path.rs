//! V8 on the slowed path (256 KiB/s, 150 ms round trip), the 363 additions
//! a second stress, and a follow stalled through a minute of additions.
//! Every run is counted, not timed: additions go one second's worth at a
//! time, each batch once the last reached its reader, and each step waits on
//! the event it needs (a piece accepted, a batch arrived, a page finished),
//! never on a stretch of time. The live-text latencies the runs report are
//! read on the link's clock and only reported.

use std::time::Duration;

use agentstudio_link_core::{FollowEffect, LinkInstant};
use agentstudio_link_quiche::{
    DaemonCommand, GatewayCommand, GatewayOutput, HistoryWrite, NegativeControls, SourceEvent,
    WindowProfile,
};
use agentstudio_link_wire::wire_limits::{MAX_ITEM_BYTES, OFFER_PIECE_BYTES};
use agentstudio_link_wire::{EventNumber, FollowEnd, PageEnd, RequestId};

use crate::shaped_relay::PHONE_PATH;
use crate::socket_harness::{
    LinkPair, ScriptedSessions, assert_memory, focus, item, newest_page, session,
};

/// The live-text percentiles a run observed, reported, not ranked: D19's
/// margins are paired two-Mac numbers, not loopback ones.
fn report_latencies(label: &str, mut latencies: Vec<Duration>) {
    latencies.sort();
    // The nearest-rank percentile, floored, in whole percent.
    let at = |percent: usize| {
        latencies
            .get(latencies.len().saturating_sub(1) * percent / 100)
            .copied()
            .unwrap_or_default()
    };
    println!(
        "{label}: {} live events, p50 {:?}, p90 {:?}, p99 {:?}, max {:?}",
        latencies.len(),
        at(50),
        at(90),
        at(99),
        latencies.last().copied().unwrap_or_default()
    );
}

/// Live text for session a written one second's additions at a time while
/// the gateway is read: a batch goes out at once, and the next goes only
/// once every event of this one has reached the gateway. The run is counted,
/// not paced on time, and the page asked beside it moves all the while.
struct LiveRun {
    /// The page whose outcome the run reads to its end.
    page: RequestId,
    /// Batches written whatever the page does.
    batches: u64,
    /// Whether batches keep going until the page is published or ended.
    until_the_page_is_done: bool,
    /// Sent to the gateway before the middle batch goes out.
    midway: Option<GatewayCommand>,
    frame_len: usize,
}

/// Hang protection for a run that writes until its page is done.
const MOST_LIVE_BATCHES: u64 = 200;

/// What the gateway handed on while a live run went on.
#[derive(Debug, Default)]
struct Collected {
    events: Vec<u64>,
    /// From a batch's send to each of its events reaching the gateway, on
    /// the link's clock: reported, not ranked.
    latencies: Vec<Duration>,
    page_published: bool,
    page_ended: Option<PageEnd>,
}

impl Collected {
    fn page_done(&self) -> bool {
        self.page_published || self.page_ended.is_some()
    }
}

/// Reads one live event or the outcome of `page` from the gateway.
async fn read_live_or_page(
    pair: &mut LinkPair,
    page: RequestId,
    batch_sent_at: LinkInstant,
    collected: &mut Collected,
) {
    let output = pair
        .expect(|output| match output {
            GatewayOutput::LiveEvent { .. } => Some(output.clone()),
            GatewayOutput::PagePublished { request, .. }
            | GatewayOutput::PageEnded { request, .. }
                if *request == page =>
            {
                Some(output.clone())
            }
            _ => None,
        })
        .await
        .expect("live text and the page keep moving");
    match output {
        GatewayOutput::LiveEvent { event, .. } => {
            let arrived = pair.gateway.now().as_millis();
            collected.latencies.push(Duration::from_millis(
                arrived.saturating_sub(batch_sent_at.as_millis()),
            ));
            collected.events.push(event.0);
        }
        GatewayOutput::PagePublished { .. } => collected.page_published = true,
        GatewayOutput::PageEnded { end, .. } => collected.page_ended = Some(end),
        _ => {}
    }
}

/// Writes the run's batches, events numbered from 1, reading the gateway
/// until each batch arrived, then until the page is published or ended.
async fn run_live(pair: &mut LinkPair, mut run: LiveRun) -> (Collected, u64) {
    let mut collected = Collected::default();
    let mut written = 0;
    let mut batch = 0;
    let mut batch_sent_at = pair.gateway.now();
    while batch < run.batches
        || (run.until_the_page_is_done && !collected.page_done() && batch < MOST_LIVE_BATCHES)
    {
        if batch == run.batches / 2
            && let Some(command) = run.midway.take()
        {
            pair.send(command);
        }
        batch_sent_at = pair.gateway.now();
        send_live(pair, written + 1, ADDITIONS_A_SECOND, run.frame_len);
        written += ADDITIONS_A_SECOND;
        while collected.events.last() != Some(&written) {
            read_live_or_page(pair, run.page, batch_sent_at, &mut collected).await;
        }
        batch += 1;
    }
    while !collected.page_done() {
        read_live_or_page(pair, run.page, batch_sent_at, &mut collected).await;
    }
    (collected, written)
}

/// What V8's shaped-path offer and order oracle reads from one switch.
#[derive(Debug)]
pub struct SwitchOutcome {
    /// Bytes of the old page the daemon wrote after the new session's
    /// request arrived and before the new session's last write: what the
    /// switch waited behind. The new session's 30 KB page is ready from its
    /// request on and never fills a stream window, so the product writes
    /// none (an empty rank is skipped only when it is empty, R13).
    pub old_page_bytes_ahead_of_the_new_session: usize,
    pub largest_history_write: usize,
    pub new_session_published_first: bool,
    /// From the new request to the new session's page being shown.
    pub new_page_shown_after: Duration,
}

impl SwitchOutcome {
    /// V8: the new session's bytes leave ahead of the rest of the old page
    /// (it is ready from the moment its request arrives, so no byte of the
    /// old page may be written before its last), and no single write of
    /// history is larger than one piece.
    pub fn passes_offer_and_order_oracle(&self) -> bool {
        self.old_page_bytes_ahead_of_the_new_session == 0
            && self.largest_history_write <= OFFER_PIECE_BYTES
    }
}

/// Old-page bytes written before the new session's last write.
fn old_bytes_ahead(order: &[HistoryWrite]) -> usize {
    let Some(last) = order.iter().rposition(|write| write.on_screen) else {
        return order.iter().map(|write| write.bytes).sum();
    };
    order[..last]
        .iter()
        .filter(|write| !write.on_screen)
        .map(|write| write.bytes)
        .sum()
}

/// On the slowed path, a 500 KB page of session a (inside a page's room) is
/// in flight; the screen switches to b, whose request names the switch.
pub async fn switch_on_the_slowed_path(daemon_controls: NegativeControls) -> SwitchOutcome {
    let source = ScriptedSessions::default()
        .with_page("a", vec![100_000; 5])
        .with_page("b", vec![10_000; 3]);
    let mut pair = LinkPair::start_on(
        source,
        WindowProfile::Narrow,
        NegativeControls::none(),
        daemon_controls,
        Some(Some(PHONE_PATH)),
    )
    .await;
    println!("settings receipt (slowed path): {}", pair.receipt.summary());
    pair.hello_accepted().await;
    pair.send(GatewayCommand::RequestPage(newest_page(
        1,
        "a",
        &focus(1, "a"),
    )));
    pair.reads_started(&[RequestId(1)]).await;
    // Page 1 in flight: its first piece accepted, so it is well inside its
    // first 64 KiB stream window and still has credit when the new session's
    // request arrives. A build that does not put the new session first then
    // writes old-page bytes ahead of it.
    pair.wait_until("a piece of page 1 was accepted", |pair| {
        pair.daemon
            .stats()
            .history_bytes_accepted
            .get(&RequestId(1))
            .is_some_and(|accepted| *accepted >= OFFER_PIECE_BYTES as u64)
    })
    .await;
    let switched = pair.gateway.now();
    // The request names the switch, so the daemon applies it, and starts
    // its record of history writes, in the same step that makes the new
    // session's page ready. The switch message follows and changes nothing.
    pair.send(GatewayCommand::RequestPage(newest_page(
        2,
        "b",
        &focus(2, "b"),
    )));
    pair.reads_started(&[RequestId(2)]).await;
    pair.send(GatewayCommand::Switch(focus(2, "b")));
    let mut first = None;
    let mut new_page_shown_after = None;
    while new_page_shown_after.is_none() {
        let published = pair
            .expect(|output| match output {
                GatewayOutput::PagePublished { request, .. } => Some(*request),
                _ => None,
            })
            .await
            .expect("the new session's page is shown");
        first.get_or_insert(published);
        if published == RequestId(2) {
            let shown_at = pair.gateway.now();
            new_page_shown_after = Some(Duration::from_millis(
                shown_at.as_millis() - switched.as_millis(),
            ));
        }
    }
    let new_page_shown_after = new_page_shown_after.unwrap_or_default();
    // Both pages are finished before the record is read: every history
    // write of the run counts toward the largest, and the order is whole.
    pair.wait_until("both pages finished", |pair| {
        let finishes = pair.daemon.stats().page_finishes;
        [RequestId(1), RequestId(2)]
            .iter()
            .all(|request| finishes.iter().any(|finish| finish.request == *request))
    })
    .await;
    let stats = pair.daemon.stats();
    let outcome = SwitchOutcome {
        old_page_bytes_ahead_of_the_new_session: old_bytes_ahead(&stats.offered_order),
        largest_history_write: stats.largest_history_write,
        new_session_published_first: first == Some(RequestId(2)),
        new_page_shown_after,
    };
    println!(
        "switch on the slowed path ({}): first writes after the request {:?}; {outcome:?}",
        if daemon_controls.whole_page_writes {
            "whole-page writes"
        } else {
            "product"
        },
        stats.offered_order.iter().take(8).collect::<Vec<_>>(),
    );
    outcome
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v8_on_the_slowed_path_a_switch_puts_the_new_session_first_in_pieces() {
    let outcome = switch_on_the_slowed_path(NegativeControls::none()).await;
    assert!(outcome.passes_offer_and_order_oracle(), "{outcome:?}");
    assert_eq!(
        outcome.old_page_bytes_ahead_of_the_new_session, 0,
        "nothing of the old page is written until the new session's page is: {outcome:?}"
    );
    assert!(outcome.new_session_published_first, "{outcome:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v8_on_the_slowed_path_never_pausing_live_text_and_a_waiting_page_both_move() {
    let source = ScriptedSessions::default().with_page("a", vec![50_000; 4]);
    let mut pair = LinkPair::start_on(
        source,
        WindowProfile::Narrow,
        NegativeControls::none(),
        NegativeControls::none(),
        Some(Some(PHONE_PATH)),
    )
    .await;
    pair.hello_accepted().await;
    let screen = focus(1, "a");
    pair.send(GatewayCommand::OpenFollow {
        session: session("a"),
        after: EventNumber(0),
        focus: screen.clone(),
    });
    pair.follow_open().await;
    pair.send(GatewayCommand::RequestPage(newest_page(1, "a", &screen)));
    // Four seconds' additions at least, and more until the page is shown:
    // live text never stops while the page waits.
    let (collected, written) = run_live(
        &mut pair,
        LiveRun {
            page: RequestId(1),
            batches: 4,
            until_the_page_is_done: true,
            midway: None,
            frame_len: 5,
        },
    )
    .await;
    assert!(
        collected.page_published,
        "the waiting on-screen page completes"
    );
    assert_eq!(
        collected.events,
        (1..=written).collect::<Vec<_>>(),
        "in order, once"
    );
    report_latencies(
        "slowed path, live never pauses, page waiting",
        collected.latencies,
    );
    assert_memory(&pair);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v8_363_additions_a_second_flow_while_a_frame_limit_page_is_stalled_and_cancelled() {
    let source = ScriptedSessions::default().with_page("b", vec![MAX_ITEM_BYTES]);
    let mut pair = LinkPair::start(
        source,
        WindowProfile::Narrow,
        NegativeControls::none(),
        NegativeControls::none(),
    )
    .await;
    pair.hello_accepted().await;
    let screen = focus(1, "a");
    pair.send(GatewayCommand::OpenFollow {
        session: session("a"),
        after: EventNumber(0),
        focus: screen.clone(),
    });
    pair.follow_open().await;
    pair.send(GatewayCommand::PausePageReading(RequestId(1)));
    pair.send(GatewayCommand::RequestPage(newest_page(1, "b", &screen)));
    pair.reads_started(&[RequestId(1)]).await;
    // Three seconds' additions; the cancel goes out before the middle one.
    let (collected, written) = run_live(
        &mut pair,
        LiveRun {
            page: RequestId(1),
            batches: 3,
            until_the_page_is_done: false,
            midway: Some(GatewayCommand::CancelPage(RequestId(1))),
            frame_len: 5,
        },
    )
    .await;
    assert_eq!(
        collected.events,
        (1..=written).collect::<Vec<_>>(),
        "in order, once"
    );
    report_latencies(
        "363/s with a stalled frame-limit page cancelled mid-run",
        collected.latencies,
    );
    assert_eq!(collected.page_ended, Some(PageEnd::Cancelled));
    assert!(!collected.page_published);
    pair.wait_until("the stalled page's read is cancelled", |pair| {
        pair.source
            .lock()
            .unwrap()
            .cancelled
            .contains(&RequestId(1))
    })
    .await;
    assert_memory(&pair);
}

/// Sends `count` live events for session a, from `first`, at once.
fn send_live(pair: &LinkPair, first: u64, count: u64, frame_len: usize) {
    for event in first..first + count {
        pair.daemon.send(DaemonCommand::Live {
            session: session("a"),
            event: SourceEvent {
                event: EventNumber(event),
                frame: item(event, frame_len),
            },
        });
    }
}

/// The busy turn's additions in one second (R7's stress rate).
const ADDITIONS_A_SECOND: u64 = 363;
/// A minute of them, counted, not timed.
const SECONDS_STALLED: u64 = 60;
/// Live events read before the reader stops.
const WARM_UP_EVENTS: u64 = 10;

/// V8: "the gateway end stops reading its live follow for a minute during a
/// busy turn: the daemon end cuts the follow off and its memory stays within
/// its limit". The minute is its additions, 60 times 363 of 200 B, sent one
/// second's worth at a time; each second waits until the daemon took it, so
/// the traffic spans many turns, and no step waits on a stretch of time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v8_a_follow_the_gateway_stops_reading_for_a_minute_is_cut_off_within_memory() {
    let mut pair = LinkPair::start(
        ScriptedSessions::default(),
        WindowProfile::Narrow,
        NegativeControls::none(),
        NegativeControls::none(),
    )
    .await;
    pair.hello_accepted().await;
    pair.send(GatewayCommand::OpenFollow {
        session: session("a"),
        after: EventNumber(0),
        focus: focus(1, "a"),
    });
    pair.follow_open().await;
    // The follow is live first; then the reader stops during a busy turn.
    send_live(&pair, 1, WARM_UP_EVENTS, 200);
    for expected in 1..=WARM_UP_EVENTS {
        let event = pair
            .expect(|output| match output {
                GatewayOutput::LiveEvent { event, .. } => Some(event.0),
                _ => None,
            })
            .await;
        assert_eq!(event, Some(expected), "the warm-up arrives in order");
    }
    pair.send(GatewayCommand::PauseFollowReading);
    let last = WARM_UP_EVENTS + SECONDS_STALLED * ADDITIONS_A_SECOND;
    for second in 0..SECONDS_STALLED {
        let taken_before = pair.daemon.stats().live_events_taken;
        let first = WARM_UP_EVENTS + 1 + second * ADDITIONS_A_SECOND;
        send_live(&pair, first, ADDITIONS_A_SECOND, 200);
        pair.wait_until("the daemon took this second's additions", |pair| {
            pair.daemon.stats().live_events_taken >= taken_before + ADDITIONS_A_SECOND
        })
        .await;
    }
    let daemon = pair.daemon.stats();
    println!(
        "a minute of additions to a stalled follow ({} taken): daemon cut off {} follow(s), \
         daemon tracked peak {} B",
        daemon.live_events_taken, daemon.follows_cut_off, daemon.peak_tracked_bytes
    );
    assert!(
        daemon.live_events_taken >= last,
        "every addition reached the daemon"
    );
    assert!(
        daemon.follows_cut_off >= 1,
        "the daemon cuts the follow off"
    );
    pair.send(GatewayCommand::ResumeFollowReading);
    // What the gateway reads after resuming: the events queued before the
    // cut-off, then the follow's named ending on the wire, then the follow
    // machine's answer to it. Nothing written after the cut-off arrives.
    let mut ending = None;
    let mut last_event = WARM_UP_EVENTS;
    while ending.is_none() {
        let output = pair
            .expect(|output| match output {
                GatewayOutput::LiveEvent { .. } | GatewayOutput::FollowEnded(_) => {
                    Some(output.clone())
                }
                _ => None,
            })
            .await
            .expect("the cut-off reaches the gateway");
        match output {
            GatewayOutput::LiveEvent { event, .. } => {
                assert_eq!(event.0, last_event + 1, "in order, once, up to the cut-off");
                last_event = event.0;
            }
            GatewayOutput::FollowEnded(end) => ending = Some(end),
            _ => {}
        }
    }
    let effect = pair
        .expect(|output| match output {
            GatewayOutput::Follow(effect) => Some(*effect),
            _ => None,
        })
        .await;
    println!(
        "the gateway after resuming: events through {last_event} of {last}, wire ending \
         {ending:?}, then {effect:?}"
    );
    assert_eq!(
        ending,
        Some(FollowEnd::Continue),
        "the daemon's cut-off is the named ending continue (R17)"
    );
    assert_eq!(
        effect,
        Some(FollowEffect::NeedBaseline),
        "nothing was witnessed, so the gateway takes a new witnessed baseline"
    );
    assert!(last_event < last, "the follow was cut off, not drained");
    assert_memory(&pair);
}
