//! V13: the same real-socket pair with deliberate wrong builds, each failing
//! its owning oracle while the product build passes the same run.

use std::time::Duration;

use agentstudio_link_core::LinkInstant;
use agentstudio_link_quiche::{
    DaemonCommand, GatewayCommand, GatewayOutput, LocalWakePageRead, NegativeControls, SourceEvent,
    WindowProfile,
};
use agentstudio_link_wire::wire_limits::OFFER_PIECE_BYTES;
use agentstudio_link_wire::{
    CURRENT_WIRE_VERSION, ConnectionNumber, EventNumber, LinkFrame, LinkMessage, PageEnd,
    RequestId, encode_link_frame,
};

use crate::shaped_relay::PHONE_PATH;
use crate::socket_harness::{LinkPair, ScriptedSessions, focus, item, newest_page, session};
use crate::v8_shaped_path::switch_on_the_slowed_path;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v13_whole_page_writes_fail_v8s_slowed_path_offer_and_order_oracle() {
    let product = switch_on_the_slowed_path(NegativeControls::none()).await;
    assert!(
        product.passes_offer_and_order_oracle(),
        "product build: {product:?}"
    );
    if !cfg!(feature = "test-support") {
        println!("negative control needs --features test-support; product half only");
        return;
    }
    assert_eq!(product.old_page_bytes_ahead_of_the_new_session, 0);
    let wrong = switch_on_the_slowed_path(NegativeControls {
        whole_page_writes: true,
        ..NegativeControls::none()
    })
    .await;
    assert!(
        !wrong.passes_offer_and_order_oracle(),
        "a build that writes a whole page in one go must fail the oracle: {wrong:?}"
    );
    // Why it fails, read in the daemon's record of what it wrote: after the
    // new session's request arrived, the old page's unchunked write took
    // the send room first each turn, so the switch waited behind it; and
    // its writes are larger than one piece.
    assert!(
        wrong.old_page_bytes_ahead_of_the_new_session > 0,
        "the switch waits behind the old page: {wrong:?}"
    );
    assert!(
        wrong.largest_history_write > OFFER_PIECE_BYTES,
        "a single history write is larger than one piece: {wrong:?}"
    );
    println!(
        "the switch waited behind {} B of the old page (product: {} B); new page shown after \
         {:?} (product: {:?})",
        wrong.old_page_bytes_ahead_of_the_new_session,
        product.old_page_bytes_ahead_of_the_new_session,
        wrong.new_page_shown_after,
        product.new_page_shown_after
    );
}

/// What one reconnect run shows, each count read at its own boundary.
#[derive(Debug)]
struct ReconnectOutcome {
    publications: u32,
    /// Old-connection bytes already at the gateway when it abandoned the
    /// connection, dropped and counted by the retirement turn.
    dropped_at_retirement: u64,
    /// Counted after the abandonment was observed, to the end of the run.
    dropped_after_retirement: u64,
    /// The daemon's receipt: its side for the old connection had not
    /// finished page 1 when the new connection's page was shown, and then
    /// did (the transport accepted the page's ending and clean finish).
    old_completion_written_after_the_new_page: bool,
    /// Bytes the relay delivered to the old connection's address after the
    /// old path came back: the old connection's late completion (only the
    /// old connection uses the relay).
    old_path_bytes_after_the_new_page: u64,
    /// Pages shown from the old connection after it was lost.
    old_connection_pages_shown: u32,
}

fn frame_on(connection: ConnectionNumber, message: LinkMessage) -> Vec<u8> {
    encode_link_frame(&LinkFrame {
        version: CURRENT_WIRE_VERSION,
        connection,
        message,
    })
    .unwrap()
}

/// Connection 1 carries page 1 through a relay. Its first item crosses and
/// sits unread at the gateway (the page's consumer is paused); then the old
/// path blacks out and the gateway abandons connection 1. The page is
/// answered on connection 2 (dialled straight to the daemon) and shown.
/// Only then does the daemon's side for connection 1 write the page's
/// ending and finish it, into the blacked-out path; then the old path comes
/// back and that late completion travels to the old connection's address.
async fn late_old_completion(gateway_controls: NegativeControls) -> ReconnectOutcome {
    let source = ScriptedSessions {
        raw_sessions: vec!["raw".to_owned()],
        ..ScriptedSessions::default()
    };
    let mut pair = LinkPair::start_on(
        source,
        WindowProfile::Narrow,
        gateway_controls,
        NegativeControls::none(),
        Some(Some(PHONE_PATH)),
    )
    .await;
    pair.hello_accepted().await;
    let old = pair.gateway.current_connection().unwrap();
    pair.send(GatewayCommand::PausePageReading(RequestId(1)));
    pair.send(GatewayCommand::RequestPage(newest_page(
        1,
        "raw",
        &focus(1, "raw"),
    )));
    pair.reads_started(&[RequestId(1)]).await;
    let own = item(1, 1_000);
    let whole = PageEnd::Whole {
        as_of: 1,
        item_count: 1,
    };
    let item_frame = frame_on(old, LinkMessage::PageItem(own.clone()));
    let item_frame_len = item_frame.len() as u64;
    let relay_before_item = pair.relay.as_ref().unwrap().bytes_toward_gateway();
    let reads_before_item = pair.gateway.stats().packet_reads;
    pair.daemon.send(DaemonCommand::RawPageBytesOnConnection {
        connection: old,
        request: RequestId(1),
        bytes: item_frame,
        fin: false,
    });
    // The item crosses the slowed path and the gateway reads the packets
    // that carried it (the page's consumer is paused, so it stays in the
    // transport); then the old path blacks out.
    pair.wait_until(
        "the item crossed the relay and the gateway read it in",
        |pair| {
            pair.relay.as_ref().unwrap().bytes_toward_gateway() - relay_before_item
                >= item_frame_len
                && pair.gateway.stats().packet_reads > reads_before_item
        },
    )
    .await;
    pair.relay.as_ref().unwrap().black_out();
    let before_abandon = pair.gateway.stats().stale_frames_dropped;
    pair.send(GatewayCommand::AbandonConnection);
    let lost = pair
        .expect(|output| match output {
            GatewayOutput::ConnectionLost { connection } => Some(*connection),
            _ => None,
        })
        .await
        .expect("the old connection is abandoned");
    assert_eq!(lost, old);
    // Strictly after the abandonment: the retirement turn has run.
    let after_abandon = pair.gateway.stats().stale_frames_dropped;
    pair.send(GatewayCommand::ResumePageReading(RequestId(1)));
    pair.dial_again(pair.daemon_addr).await;
    pair.hello_accepted().await;
    let new = pair.gateway.current_connection().unwrap();
    pair.wait_until("the new connection asked for page 1 again", |pair| {
        let source = pair.source.lock().unwrap();
        source
            .reads
            .iter()
            .filter(|read| **read == RequestId(1))
            .count()
            == 2
    })
    .await;
    let mut new_answer = frame_on(new, LinkMessage::PageItem(own.clone()));
    new_answer.extend(frame_on(new, LinkMessage::PageEnd(whole.clone())));
    pair.daemon.send(DaemonCommand::RawPageBytesOnConnection {
        connection: new,
        request: RequestId(1),
        bytes: new_answer,
        fin: true,
    });
    let shown_on = pair
        .expect(|output| match output {
            GatewayOutput::PagePublished {
                request,
                connection,
                ..
            } if *request == RequestId(1) => Some(*connection),
            _ => None,
        })
        .await
        .expect("the page is read again on the new connection");
    assert_eq!(shown_on, new);
    // The new page won. Only now does the old connection's side complete
    // the page, into the blacked-out path.
    let old_finish = agentstudio_link_quiche::PageFinish {
        connection: Some(old),
        request: RequestId(1),
    };
    let old_finished_before = pair.daemon.stats().page_finishes.contains(&old_finish);
    pair.daemon.send(DaemonCommand::RawPageBytesOnConnection {
        connection: old,
        request: RequestId(1),
        bytes: frame_on(old, LinkMessage::PageEnd(whole)),
        fin: true,
    });
    pair.wait_until("the old connection's side finished page 1", |pair| {
        pair.daemon.stats().page_finishes.contains(&old_finish)
    })
    .await;
    // The old path comes back; the late completion travels to the old
    // connection's address.
    let relay = pair.relay.as_ref().unwrap();
    let relay_before = relay.bytes_toward_gateway();
    relay.restore();
    let mut old_connection_pages_shown = 0;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while let Ok(Some(output)) = tokio::time::timeout_at(deadline, pair.outputs.recv()).await {
        if matches!(output, GatewayOutput::PagePublished { connection, .. } if connection == old) {
            old_connection_pages_shown += 1;
        }
    }
    let stats = pair.gateway.stats();
    let outcome = ReconnectOutcome {
        publications: stats.publications.get(&RequestId(1)).copied().unwrap_or(0),
        dropped_at_retirement: after_abandon - before_abandon,
        dropped_after_retirement: stats.stale_frames_dropped - after_abandon,
        old_completion_written_after_the_new_page: !old_finished_before,
        old_path_bytes_after_the_new_page: pair.relay.as_ref().unwrap().bytes_toward_gateway()
            - relay_before,
        old_connection_pages_shown,
    };
    println!(
        "fence {:?}: {outcome:?}",
        !gateway_controls.without_reconnect_fence
    );
    outcome
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v13_without_the_fence_a_late_old_completion_publishes_the_page_twice() {
    let fenced = late_old_completion(NegativeControls::none()).await;
    assert_eq!(fenced.publications, 1, "fenced: the page is published once");
    assert!(
        fenced.dropped_at_retirement > 0,
        "fenced: old-connection bytes at the gateway were dropped, counted: {fenced:?}"
    );
    assert!(
        fenced.old_completion_written_after_the_new_page,
        "the daemon wrote the old connection's completion only after the new page was \
         shown: {fenced:?}"
    );
    assert!(
        fenced.old_path_bytes_after_the_new_page > 0,
        "the old connection's late completion travelled the restored path: {fenced:?}"
    );
    assert_eq!(
        fenced.old_connection_pages_shown, 0,
        "fenced: nothing of the old connection is shown after it was lost: {fenced:?}"
    );
    assert_eq!(
        fenced.dropped_after_retirement, 0,
        "fenced: the retired connection is closed (M5), so its late completion is discarded \
         by the closed transport and never read: {fenced:?}"
    );
    if !cfg!(feature = "test-support") {
        println!("negative control needs --features test-support; product half only");
        return;
    }
    let unfenced = late_old_completion(NegativeControls {
        without_reconnect_fence: true,
        ..NegativeControls::none()
    })
    .await;
    assert!(
        unfenced.old_completion_written_after_the_new_page,
        "{unfenced:?}"
    );
    assert_eq!(
        unfenced.publications, 2,
        "unfenced: the late old completion publishes it a second time (round 22): {unfenced:?}"
    );
    assert_eq!(
        unfenced.old_connection_pages_shown, 1,
        "the second publication is the old connection's late completion: {unfenced:?}"
    );
}

/// Connection-window bytes the daemon's control stream may already have
/// used (its hello answer) beside the pages' history.
const CONTROL_BYTES_BESIDE_PAGES: u64 = 1024;

/// True once the transport accepted as much of these pages as the windows
/// allow: each page's stream window, or the connection window if that binds
/// first, less what the control stream used. The daemon is then blocked
/// until the gateway reads.
fn window_filled(pair: &LinkPair, requests: &[RequestId]) -> bool {
    let accepted = pair.daemon.stats().history_bytes_accepted;
    let total: u64 = requests
        .iter()
        .filter_map(|request| accepted.get(request))
        .sum();
    let pages = u64::try_from(requests.len()).unwrap();
    let blocked_at =
        (pages * pair.profile.stream_window_bytes()).min(pair.profile.connection_window_bytes());
    total + CONTROL_BYTES_BESIDE_PAGES >= blocked_at
}

/// A11 progress oracle: a stalled page whose room returns locally, with the
/// peer silent, completes within the release time (V8: "reading resumes
/// within the release time, with no packet from the daemon").
const PROGRESS_BOUND: Duration = agentstudio_link_wire::wire_limits::RELEASE_TIME;

/// What one stalled-page run shows about the read that resumed it.
#[derive(Debug)]
struct ResumedRead {
    /// Datagrams that reached the gateway from room returning to the end of
    /// the silent window: zero, as the blacked-out relay makes it.
    datagrams_in_silent_window: u64,
    resumed_at: LinkInstant,
    /// The first read that took the page's bytes on the link's own wake,
    /// with no packet behind it, within the release time.
    first_local_read: Option<LocalWakePageRead>,
}

/// Stalls a page until the daemon is blocked on its window, then silences
/// the daemon for real: the relay between them blacks out, and the test
/// waits until no datagram from the daemon is still on its way to the
/// gateway. Room then returns locally, and the first resumed read is
/// awaited for the release time while nothing from the daemon can arrive.
/// The relay stays dark; the caller restores it.
async fn stalled_page_resumes(gateway_controls: NegativeControls) -> (LinkPair, ResumedRead) {
    let source = ScriptedSessions::default().with_page("a", vec![200_000, 200_000]);
    let mut pair = LinkPair::start_on(
        source,
        WindowProfile::Narrow,
        gateway_controls,
        NegativeControls::none(),
        Some(None),
    )
    .await;
    pair.hello_accepted().await;
    let screen = focus(1, "a");
    pair.send(GatewayCommand::PausePageReading(RequestId(1)));
    pair.send(GatewayCommand::RequestPage(newest_page(1, "a", &screen)));
    pair.reads_started(&[RequestId(1)]).await;
    // The peer fills the stream window and is blocked on it.
    pair.wait_until(
        "the daemon is blocked on the page's stream window",
        |pair| window_filled(pair, &[RequestId(1)]),
    )
    .await;
    // The daemon sends nothing from here: what it sends is dropped, and
    // nothing it sent before is still on its way.
    pair.relay.as_ref().unwrap().black_out();
    pair.wait_until(
        "nothing from the daemon is on its way to the gateway",
        |pair| pair.relay.as_ref().unwrap().in_flight_toward_gateway() == 0,
    )
    .await;
    let datagrams_at_resume = pair.relay.as_ref().unwrap().datagrams_to_gateway();
    let resumed_at = pair.gateway.now();
    pair.send(GatewayCommand::ResumePageReading(RequestId(1)));
    // A bound on a wait for an event, the release time V8 names; for the
    // wrong build it runs out, which is its expected outcome.
    let _ = tokio::time::timeout(
        PROGRESS_BOUND,
        pair.wait_until("the first read on the link's own wake", |pair| {
            pair.gateway.stats().first_local_wake_page_read.is_some()
        }),
    )
    .await;
    let outcome = ResumedRead {
        datagrams_in_silent_window: pair.relay.as_ref().unwrap().datagrams_to_gateway()
            - datagrams_at_resume,
        resumed_at,
        first_local_read: pair.gateway.stats().first_local_wake_page_read,
    };
    println!(
        "local wake {:?}: {outcome:?}",
        !gateway_controls.without_local_wake
    );
    (pair, outcome)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v13_without_the_local_wake_a_stalled_page_never_completes() {
    let (mut pair, product) = stalled_page_resumes(NegativeControls::none()).await;
    assert_eq!(
        product.datagrams_in_silent_window, 0,
        "nothing from the daemon reached the gateway: {product:?}"
    );
    let first = product
        .first_local_read
        .expect("product build: room returning starts a read with no packet (A11)");
    let interval = first.at.as_millis() - product.resumed_at.as_millis();
    println!("packet-free interval from room returning to the first resumed read: {interval} ms");
    assert!(
        interval <= u64::try_from(PROGRESS_BOUND.as_millis()).unwrap(),
        "{product:?}"
    );
    // The daemon may send again: the room the local read returned reaches it,
    // and the page completes.
    pair.relay.as_ref().unwrap().restore();
    assert!(
        pair.published(1).await.is_some(),
        "product build: the page completes on local room (A11)"
    );
    if !cfg!(feature = "test-support") {
        println!("negative control needs --features test-support; product half only");
        return;
    }
    let (_wrong_pair, wrong) = stalled_page_resumes(NegativeControls {
        without_local_wake: true,
        ..NegativeControls::none()
    })
    .await;
    assert_eq!(wrong.datagrams_in_silent_window, 0, "{wrong:?}");
    assert_eq!(
        wrong.first_local_read, None,
        "the wrong build does not resume reading while the daemon sends nothing (V8, A11)"
    );
}

/// A21 reserve oracle: with three pages stalled, live text still arrives.
async fn live_text_moves_behind_stalled_pages(profile: WindowProfile) -> usize {
    let source = ScriptedSessions::default().with_page("b", vec![200_000, 200_000]);
    let mut pair = LinkPair::start(
        source,
        profile,
        NegativeControls::none(),
        NegativeControls::none(),
    )
    .await;
    println!("settings receipt: {}", pair.receipt.summary());
    pair.hello_accepted().await;
    let screen = focus(1, "a");
    pair.send(GatewayCommand::OpenFollow {
        session: session("a"),
        after: EventNumber(0),
        focus: screen.clone(),
    });
    for id in 1..=3 {
        pair.send(GatewayCommand::PausePageReading(RequestId(id)));
        pair.send(GatewayCommand::RequestPage(newest_page(id, "b", &screen)));
    }
    pair.follow_open().await;
    pair.reads_started(&[RequestId(1), RequestId(2), RequestId(3)])
        .await;
    pair.wait_until(
        "the three pages are stalled on full stream windows",
        |pair| window_filled(pair, &[RequestId(1), RequestId(2), RequestId(3)]),
    )
    .await;
    for event in 1..=20 {
        pair.daemon.send(DaemonCommand::Live {
            session: session("a"),
            event: SourceEvent {
                event: EventNumber(event),
                frame: item(event, 2_000),
            },
        });
    }
    let mut arrived = 0;
    while arrived < 20 {
        let next = tokio::time::timeout(
            PROGRESS_BOUND,
            pair.expect(|output| matches!(output, GatewayOutput::LiveEvent { .. }).then_some(())),
        )
        .await;
        if !matches!(next, Ok(Some(()))) {
            break;
        }
        arrived += 1;
    }
    arrived
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v13_a_weakened_stock_reserve_starves_live_text_behind_stalled_pages() {
    assert_eq!(
        live_text_moves_behind_stalled_pages(WindowProfile::Narrow).await,
        20,
        "product windows: live text keeps moving (A21 reserve)"
    );
    let starved = live_text_moves_behind_stalled_pages(WindowProfile::TightShared).await;
    assert!(
        starved < 20,
        "weakened reserve must starve live text behind stalled pages, got {starved} of 20"
    );
}
