//! V8 on the slowed path (256 KiB/s, 150 ms round trip), the 363 additions
//! a second stress, the minute-long stalled follow, exact sizes and clean
//! endings on sockets, release versus renewal time, and the window matrix.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agentstudio_link_core::FollowEffect;
use agentstudio_link_quiche::{
    DaemonCommand, GatewayCommand, GatewayOutput, HistoryWrite, NegativeControls, SourceEvent,
    WindowProfile,
};
use agentstudio_link_wire::wire_limits::{
    DAEMON_TRACKED_MEMORY_BYTES, GATEWAY_TRACKED_MEMORY_BYTES, MAX_ITEM_BYTES, MAX_LINK_BODY_BYTES,
    OFFER_PIECE_BYTES, RELEASE_TIME,
};
use agentstudio_link_wire::{
    ConnectionNumber, EventNumber, FollowEnd, FramingError, LinkFrame, LinkMessage, PageEnd,
    PageFailureReason, RequestId, WireVersion, encode_link_frame,
};
use tokio::time::Instant;

use crate::relay::PHONE_PATH;
use crate::support::{
    LinkPair, OUTCOME_LIMIT, ScriptedSessions, focus, item, native_rss_bytes, newest_page, session,
};

/// The live-text percentiles a run observed, reported, not ranked: D19's
/// margins are paired two-Mac numbers, not loopback ones.
fn report_latencies(label: &str, mut latencies: Vec<Duration>) {
    latencies.sort();
    let at = |fraction: f64| {
        latencies
            .get(((latencies.len() as f64 - 1.0) * fraction) as usize)
            .copied()
            .unwrap_or_default()
    };
    println!(
        "{label}: {} live events, p50 {:?}, p90 {:?}, p99 {:?}, max {:?}",
        latencies.len(),
        at(0.5),
        at(0.9),
        at(0.99),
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
    let total = per_second * duration.as_millis() as u64 / 1000;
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

fn assert_memory(pair: &LinkPair) {
    let gateway = pair.gateway.stats();
    let daemon = pair.daemon.stats();
    println!(
        "tracked link memory: gateway peak {} B (limit {}), daemon peak {} B (limit {}); \
         native RSS of this process (both ends) {:?} B",
        gateway.peak_tracked_bytes,
        GATEWAY_TRACKED_MEMORY_BYTES,
        daemon.peak_tracked_bytes,
        DAEMON_TRACKED_MEMORY_BYTES,
        native_rss_bytes(std::process::id())
    );
    assert!(gateway.peak_tracked_bytes <= GATEWAY_TRACKED_MEMORY_BYTES);
    assert!(daemon.peak_tracked_bytes <= DAEMON_TRACKED_MEMORY_BYTES);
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

fn page_bytes(messages: Vec<LinkMessage>) -> Vec<u8> {
    messages
        .into_iter()
        .flat_map(|message| {
            encode_link_frame(&LinkFrame {
                version: WireVersion(1),
                connection: ConnectionNumber(1),
                message,
            })
            .unwrap()
        })
        .collect()
}

async fn raw_pair() -> LinkPair {
    let mut source = ScriptedSessions::default();
    source.raw_sessions.push("raw".to_owned());
    let mut pair = LinkPair::start(
        source,
        WindowProfile::Narrow,
        NegativeControls::none(),
        NegativeControls::none(),
    )
    .await;
    pair.hello_accepted().await;
    pair
}

async fn raw_page(pair: &mut LinkPair, id: u64, bytes: Vec<u8>, fin: bool) {
    pair.send(GatewayCommand::RequestPage(newest_page(
        id,
        "raw",
        &focus(1, "raw"),
    )));
    pair.reads_started(&[RequestId(id)]).await;
    pair.daemon.send(DaemonCommand::RawPageBytes {
        request: RequestId(id),
        bytes,
        fin,
    });
}

async fn frame_refusal(pair: &mut LinkPair) -> Option<FramingError> {
    pair.expect(|output| match output {
        GatewayOutput::FrameRefused(error) => Some(error.clone()),
        _ => None,
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v8_a_516_kib_body_is_read_whole_and_one_byte_more_is_refused_before_memory() {
    // Exactly 516 KiB after the length: read whole (the layered limits let
    // it through); its content is not a valid page frame, so the page fails
    // its check and nothing is shown.
    let mut pair = raw_pair().await;
    let mut exact = (MAX_LINK_BODY_BYTES as u32).to_be_bytes().to_vec();
    exact.extend(std::iter::repeat_n(0u8, MAX_LINK_BODY_BYTES));
    raw_page(&mut pair, 1, exact, true).await;
    let refusal = frame_refusal(&mut pair).await;
    assert!(
        !matches!(refusal, Some(FramingError::OversizedLinkBody { .. })),
        "516 KiB is within the limit: {refusal:?}"
    );
    assert!(
        pair.gateway.stats().peak_tracked_bytes >= MAX_LINK_BODY_BYTES,
        "the whole body was set aside and read"
    );
    assert!(pair.gateway.stats().publications.is_empty());

    let mut pair = raw_pair().await;
    let mut over = (MAX_LINK_BODY_BYTES as u32 + 1).to_be_bytes().to_vec();
    over.extend(std::iter::repeat_n(0u8, 32 * 1024));
    raw_page(&mut pair, 2, over, false).await;
    assert_eq!(
        frame_refusal(&mut pair).await,
        Some(FramingError::OversizedLinkBody {
            declared: MAX_LINK_BODY_BYTES + 1
        })
    );
    assert!(
        pair.gateway.stats().peak_tracked_bytes < MAX_LINK_BODY_BYTES,
        "refused before memory was set aside: peak {}",
        pair.gateway.stats().peak_tracked_bytes
    );
    assert!(pair.gateway.stats().publications.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v8_only_an_ending_then_a_clean_finish_shows_a_page() {
    let mut pair = raw_pair().await;
    let item_frame = item(7, 4_000);
    let whole = || {
        page_bytes(vec![
            LinkMessage::PageItem(item_frame.clone()),
            LinkMessage::PageEnd(PageEnd::Whole {
                as_of: 9,
                item_count: 1,
            }),
        ])
    };
    // Clean: the ending frame, then a clean finish.
    raw_page(&mut pair, 1, whole(), true).await;
    let page = pair.published(1).await.expect("a clean page is shown");
    assert_eq!(page.items, vec![item_frame.clone()], "byte for byte");

    // Bytes after the ending frame: nothing of it is shown.
    let mut trailing = whole();
    trailing.push(0);
    raw_page(&mut pair, 2, trailing, true).await;
    assert_eq!(
        pair.ended(2).await,
        Some(PageEnd::Failed {
            reason: PageFailureReason::BadFrame
        })
    );

    // The ending frame with no clean finish (a reset): nothing shown.
    raw_page(&mut pair, 3, whole(), false).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    pair.daemon.send(DaemonCommand::ResetPage {
        request: RequestId(3),
    });
    assert_eq!(
        pair.ended(3).await,
        Some(PageEnd::Failed {
            reason: PageFailureReason::BadFrame
        })
    );
    let publications = pair.gateway.stats().publications;
    assert_eq!(publications.get(&RequestId(1)), Some(&1));
    assert_eq!(publications.get(&RequestId(2)), None);
    assert_eq!(publications.get(&RequestId(3)), None);
}

/// Source release, transport renewal and the next page's publication, each
/// timed on its own. On the tight-shared windows (64 KiB per stream,
/// 192 KiB per connection) three stalled pages hold the whole connection
/// allowance, so a fourth page's bytes can leave the daemon only once the
/// gateway's library has accounted cancelled streams and renewed. quiche
/// renews when less than half its window is left (`flowcontrol.rs:95`):
/// one cancelled stream (64 KiB) is not enough, the second is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v8_source_release_time_and_transport_renewal_time_are_reported_apart() {
    let source = ScriptedSessions::default().with_page("a", vec![100_000, 100_000]);
    let mut pair = LinkPair::start(
        source,
        WindowProfile::TightShared,
        NegativeControls::none(),
        NegativeControls::none(),
    )
    .await;
    println!("settings receipt: {}", pair.receipt.summary());
    pair.hello_accepted().await;
    let screen = focus(1, "a");
    for id in 1..=3 {
        pair.send(GatewayCommand::PausePageReading(RequestId(id)));
        pair.send(GatewayCommand::RequestPage(newest_page(id, "a", &screen)));
    }
    pair.reads_started(&[RequestId(1), RequestId(2), RequestId(3)])
        .await;
    // The fourth waits for a reading place.
    pair.send(GatewayCommand::RequestPage(newest_page(4, "a", &screen)));
    tokio::time::sleep(Duration::from_millis(500)).await;
    pair.send(GatewayCommand::CancelPage(RequestId(1)));
    pair.reads_started(&[RequestId(4)]).await;
    // Page 4 is asked and its read started, but the allowance has not come
    // back: the transport accepts none of page 4's bytes.
    let page_four_accepted = |pair: &LinkPair| {
        pair.daemon
            .stats()
            .history_bytes_accepted
            .get(&RequestId(4))
            .copied()
            .unwrap_or(0)
    };
    let blocked = page_four_accepted(&pair);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        page_four_accepted(&pair),
        blocked,
        "with the connection allowance spent, the transport accepts none of page 4"
    );
    let cancelled = Instant::now();
    pair.send(GatewayCommand::CancelPage(RequestId(2)));
    // Transport-accepted renewal: the first of page 4's bytes that
    // `stream_send` returns as written, once the second cancel has let the
    // gateway's library renew the connection allowance.
    let renewal = loop {
        if page_four_accepted(&pair) > blocked {
            break cancelled.elapsed();
        }
        assert!(
            cancelled.elapsed() < OUTCOME_LIMIT,
            "the allowance never came back"
        );
        tokio::time::sleep(Duration::from_millis(1)).await;
    };
    pair.published(4).await.expect("the next page completes");
    let shown = cancelled.elapsed();
    pair.wait_until("the source read is cancelled", |pair| {
        pair.source
            .lock()
            .unwrap()
            .cancelled_at
            .contains_key(&RequestId(2))
    })
    .await;
    let release = pair.source.lock().unwrap().cancelled_at[&RequestId(2)] - cancelled;
    println!(
        "from the cancel: source release {release:?} (A9 bound {RELEASE_TIME:?}); \
         transport-accepted renewal (page 4's first bytes accepted, {blocked} B before) \
         {renewal:?}; next 200 KB page shown {shown:?}"
    );
    assert!(
        release <= RELEASE_TIME,
        "the scripted read is cancelled within the release time"
    );
    assert!(
        renewal < shown,
        "renewal is timed apart from the page's transfer and publication"
    );
    assert_memory(&pair);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v8_each_window_profile_completes_a_stalled_page_once_and_records_its_settings() {
    for profile in [
        WindowProfile::Narrow,
        WindowProfile::Wide,
        WindowProfile::TightShared,
    ] {
        let source = ScriptedSessions::default().with_page("a", vec![100_000, 100_000]);
        let mut pair = LinkPair::start(
            source,
            profile,
            NegativeControls::none(),
            NegativeControls::none(),
        )
        .await;
        println!("settings receipt: {}", pair.receipt.summary());
        assert!(pair.receipt.is_bbr_v2_with_fixed_windows());
        pair.hello_accepted().await;
        pair.send(GatewayCommand::PausePageReading(RequestId(1)));
        pair.send(GatewayCommand::RequestPage(newest_page(
            1,
            "a",
            &focus(1, "a"),
        )));
        pair.reads_started(&[RequestId(1)]).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        pair.send(GatewayCommand::ResumePageReading(RequestId(1)));
        let page = tokio::time::timeout(OUTCOME_LIMIT, pair.published(1)).await;
        assert!(
            matches!(page, Ok(Some(_))),
            "{profile:?}: the stalled page completes"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            pair.gateway.stats().publications.get(&RequestId(1)),
            Some(&1),
            "{profile:?}: published once"
        );
    }
}
