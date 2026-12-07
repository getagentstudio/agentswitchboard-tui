//! V13: the same real-socket pair with deliberate wrong builds, each failing
//! its owning oracle while the product build passes the same run.

use std::time::Duration;

use agentstudio_link_quiche::{
    DaemonCommand, GatewayCommand, GatewayOutput, NegativeControls, SourceEvent, WindowProfile,
};
use agentstudio_link_wire::limits::OFFER_PIECE_BYTES;
use agentstudio_link_wire::{EventNumber, RequestId};

use crate::relay::PHONE_PATH;
use crate::support::{LinkPair, ScriptedSessions, focus, item, newest_page, session};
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

/// What one reconnect run shows at the gateway.
#[derive(Debug)]
struct ReconnectOutcome {
    publications: u32,
    /// Old-connection bytes the fence read and dropped, counted.
    stale_frames_dropped: u64,
}

/// Connection 1 carries a page through a relay that blacks out mid-page.
/// The page's consumer is paused, so the prefix that crossed sits unread at
/// the gateway when it abandons connection 1: old bytes that have arrived.
/// The page lands on connection 2; then the old path comes back and the old
/// connection's completion arrives late.
async fn late_old_completion(gateway_controls: NegativeControls) -> ReconnectOutcome {
    let source = ScriptedSessions::default().with_page("a", vec![100_000; 4]);
    let mut pair = LinkPair::start_on(
        source,
        WindowProfile::Narrow,
        gateway_controls,
        NegativeControls::none(),
        Some(Some(PHONE_PATH)),
    )
    .await;
    pair.hello_accepted().await;
    pair.send(GatewayCommand::PausePageReading(RequestId(1)));
    pair.send(GatewayCommand::RequestPage(newest_page(
        1,
        "a",
        &focus(1, "a"),
    )));
    pair.reads_started(&[RequestId(1)]).await;
    // A prefix crosses the slowed path, then the old path blacks out.
    tokio::time::sleep(Duration::from_millis(400)).await;
    pair.relay.as_ref().unwrap().black_out();
    let stale_before = pair.gateway.stats().stale_frames_dropped;
    pair.send(GatewayCommand::AbandonConnection);
    let lost = pair
        .expect(|output| matches!(output, GatewayOutput::ConnectionLost { .. }).then_some(()))
        .await;
    assert!(lost.is_some());
    pair.send(GatewayCommand::ResumePageReading(RequestId(1)));
    pair.dial_again(pair.daemon_addr).await;
    pair.hello_accepted().await;
    assert!(
        pair.published(1).await.is_some(),
        "the page is read again on the new connection"
    );
    // The old path comes back; its late completion arrives.
    pair.relay.as_ref().unwrap().restore();
    tokio::time::sleep(Duration::from_secs(5)).await;
    let stats = pair.gateway.stats();
    let outcome = ReconnectOutcome {
        publications: stats.publications.get(&RequestId(1)).copied().unwrap_or(0),
        stale_frames_dropped: stats.stale_frames_dropped - stale_before,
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
        fenced.stale_frames_dropped > 0,
        "fenced: old-connection bytes reached the gateway and were dropped, counted: {fenced:?}"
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
    assert_eq!(
        unfenced.publications, 2,
        "unfenced: the late old completion publishes it a second time (round 22): {unfenced:?}"
    );
}

/// A11 progress oracle: a stalled page whose room returns locally, with the
/// peer silent, completes within the release time (V8: "reading resumes
/// within the release time, with no packet from the daemon").
const PROGRESS_BOUND: Duration = agentstudio_link_wire::limits::RELEASE_TIME;

/// Stalls a page until the daemon is blocked on its window, lets the link go
/// quiet, then returns room locally. True if the page completed in bound.
async fn stalled_page_completes(gateway_controls: NegativeControls) -> bool {
    let source = ScriptedSessions::default().with_page("a", vec![200_000, 200_000]);
    let mut pair = LinkPair::start(
        source,
        WindowProfile::Narrow,
        gateway_controls,
        NegativeControls::none(),
    )
    .await;
    pair.hello_accepted().await;
    let screen = focus(1, "a");
    pair.send(GatewayCommand::PausePageReading(RequestId(1)));
    pair.send(GatewayCommand::RequestPage(newest_page(1, "a", &screen)));
    // The peer fills the stream window and goes silent.
    tokio::time::sleep(Duration::from_millis(500)).await;
    pair.send(GatewayCommand::ResumePageReading(RequestId(1)));
    let completed = tokio::time::timeout(
        PROGRESS_BOUND,
        pair.expect(|output| match output {
            GatewayOutput::PagePublished { request, .. } if *request == RequestId(1) => Some(()),
            _ => None,
        }),
    )
    .await;
    matches!(completed, Ok(Some(())))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v13_without_the_local_wake_a_stalled_page_never_completes() {
    assert!(
        stalled_page_completes(NegativeControls::none()).await,
        "product build: the page completes on local room (A11)"
    );
    if !cfg!(feature = "test-support") {
        println!("negative control needs --features test-support; product half only");
        return;
    }
    let wrong = NegativeControls {
        without_local_wake: true,
        ..NegativeControls::none()
    };
    assert!(
        !stalled_page_completes(wrong).await,
        "wrong build without the local wake must stall (round 22: 6 of 6 published nothing)"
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
    tokio::time::sleep(Duration::from_millis(500)).await;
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
