//! V8 on the slowed path (256 KiB/s, 150 ms round trip), the 363 additions
//! a second stress, and the minute-long stalled follow.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agentstudio_link_core::FollowEffect;
use agentstudio_link_quiche::{
    DaemonCommand, GatewayCommand, GatewayOutput, HistoryWrite, NegativeControls, SourceEvent,
    WindowProfile,
};
use agentstudio_link_wire::wire_limits::{MAX_ITEM_BYTES, OFFER_PIECE_BYTES};
use agentstudio_link_wire::{EventNumber, FollowEnd, PageEnd, RequestId};
use tokio::time::Instant;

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

/// Live events being written at a steady rate by a task of their own.
struct LiveRun {
    sent: Arc<Mutex<BTreeMap<u64, Instant>>>,
    task: tokio::task::JoinHandle<()>,
    first: u64,
    last: u64,
}

/// Starts writing live events at `per_second` for `duration`, recording each
/// event's send time, while the caller keeps reading the gateway.
fn start_live(
    pair: &LinkPair,
    per_second: u64,
    duration: Duration,
    first: u64,
    frame_len: usize,
) -> LiveRun {
    let total = per_second * u64::try_from(duration.as_millis()).unwrap() / 1000;
    let sent = Arc::new(Mutex::new(BTreeMap::new()));
    let daemon = pair.daemon.clone();
    let record = sent.clone();
    let task = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_nanos(1_000_000_000 / per_second));
        for event in first..first + total {
            ticker.tick().await;
            record.lock().unwrap().insert(event, Instant::now());
            daemon.send(DaemonCommand::Live {
                session: session("a"),
                event: SourceEvent {
                    event: EventNumber(event),
                    frame: item(event, frame_len),
                },
            });
        }
    });
    LiveRun {
        sent,
        task,
        first,
        last: first + total - 1,
    }
}

/// What the gateway handed on while a live run went on.
#[derive(Debug, Default)]
struct Collected {
    events: Vec<u64>,
    latencies: Vec<Duration>,
    page_published: bool,
    page_ended: Option<PageEnd>,
}

/// Reads the gateway until every event of `run` arrived and, when `page` is
/// given, that page was published or ended.
async fn collect(pair: &mut LinkPair, run: &LiveRun, page: Option<RequestId>) -> Collected {
    let mut collected = Collected::default();
    let page_done = |collected: &Collected| {
        page.is_none() || collected.page_published || collected.page_ended.is_some()
    };
    while !(collected.events.last() == Some(&run.last) && page_done(&collected)) {
        let output = pair
            .expect(|output| match output {
                GatewayOutput::LiveEvent { .. } => Some(output.clone()),
                GatewayOutput::PagePublished { request, .. }
                | GatewayOutput::PageEnded { request, .. }
                    if Some(*request) == page =>
                {
                    Some(output.clone())
                }
                _ => None,
            })
            .await
            .expect("live text and the page keep moving");
        match output {
            GatewayOutput::LiveEvent { event, .. } => {
                if let Some(at) = run.sent.lock().unwrap().get(&event.0) {
                    collected.latencies.push(at.elapsed());
                }
                collected.events.push(event.0);
            }
            GatewayOutput::PagePublished { .. } => collected.page_published = true,
            GatewayOutput::PageEnded { end, .. } => collected.page_ended = Some(end),
            _ => {}
        }
    }
    collected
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
    tokio::time::sleep(Duration::from_millis(500)).await;
    let switched = Instant::now();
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
            new_page_shown_after = Some(switched.elapsed());
        }
    }
    let new_page_shown_after = new_page_shown_after.unwrap_or_default();
    // Let the new session's page drain fully before the order is read.
    tokio::time::sleep(Duration::from_millis(300)).await;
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
    let run = start_live(&pair, 363, Duration::from_secs(4), 1, 5);
    pair.send(GatewayCommand::RequestPage(newest_page(1, "a", &screen)));
    let collected = collect(&mut pair, &run, Some(RequestId(1))).await;
    run.task.await.unwrap();
    assert!(
        collected.page_published,
        "the waiting on-screen page completes"
    );
    assert_eq!(
        collected.events,
        (run.first..=run.last).collect::<Vec<_>>(),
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
    let cancel_at = Instant::now() + Duration::from_millis(1_500);
    let gateway = pair.gateway.clone();
    let canceller = tokio::spawn(async move {
        tokio::time::sleep_until(cancel_at).await;
        gateway.send(GatewayCommand::CancelPage(RequestId(1)));
    });
    let run = start_live(&pair, 363, Duration::from_secs(3), 1, 5);
    let collected = collect(&mut pair, &run, Some(RequestId(1))).await;
    canceller.await.unwrap();
    run.task.await.unwrap();
    assert_eq!(
        collected.events,
        (run.first..=run.last).collect::<Vec<_>>(),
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
    let warm_up = start_live(&pair, 100, Duration::from_millis(100), 1, 200);
    let collected = collect(&mut pair, &warm_up, None).await;
    warm_up.task.await.unwrap();
    assert_eq!(collected.events.len() as u64, warm_up.last);
    pair.send(GatewayCommand::PauseFollowReading);
    // A busy turn for a minute: 363 additions a second the reader never reads.
    let run = start_live(&pair, 363, Duration::from_secs(60), warm_up.last + 1, 200);
    run.task.await.unwrap();
    let daemon = pair.daemon.stats();
    println!(
        "minute-long stalled follow: daemon cut off {} follow(s), daemon tracked peak {} B",
        daemon.follows_cut_off, daemon.peak_tracked_bytes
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
    let mut last_event = warm_up.last;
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
        "the gateway after resuming: events through {last_event} of {}, wire ending {ending:?}, \
         then {effect:?}",
        run.last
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
    assert!(last_event < run.last, "the follow was cut off, not drained");
    assert_memory(&pair);
}
