//! R41's paired local-versus-link timing harness run across the real link,
//! as an estimator only: each pair is the same newest-20 page read straight
//! from the Router on this Mac and through the daemon and the link, timed on
//! the run's one injected clock (Tokio's, read in whole milliseconds).
//!
//! This proves the harness runs on real reads and reports paired quantiles;
//! it closes no part of R41's bar, which is timed to the screen's store
//! across 1,000 or more pairs in the compiled TUI.

use std::num::NonZeroUsize;

use agentstudio_daemon::paired_timing::{
    BootstrapPlan, PairedSample, PairedTimingReport, Quantile,
};
use agentstudio_daemon::router_call_shapes::router_request;
use agentstudio_daemon::router_http_client::{
    ReaderSessionId, RouterCredential, RouterHttpClient, RouterReadTool as HttpTool,
};
use agentstudio_gateway::session::session_source::{
    SessionSource, SourcePageOutcome, SourcePageSelector,
};
use agentstudio_link_wire::{RouterCallArguments, RouterReadTool};
use tokio_util::sync::CancellationToken;

use crate::fake_session_router::RouterFaults;
use crate::live_link_scene::{FORTY, LiveLinkScene, SceneClock, link_session, page_read};
use crate::v2_live_link::NEWEST_TWENTY;

const PAIRS: usize = 30;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r41_estimator_only_paired_timing_runs_across_the_real_link() {
    // Arrange: one clock for both sides, so the skew bound is zero.
    let mut scene = LiveLinkScene::start(RouterFaults::default(), SceneClock::Tokio).await;
    scene.connect().await;
    let source = scene.source();
    let client = RouterHttpClient::new(scene.router.address);
    let credential = RouterCredential::from_ticket_bytes(scene.ticket().as_bytes()).unwrap();
    let reader = ReaderSessionId::new("paired-timing-on-this-mac".to_owned()).unwrap();
    let local_request = router_request(
        RouterReadTool::Page,
        &RouterCallArguments::new(NEWEST_TWENTY.as_bytes().to_vec()).unwrap(),
        &scene.central.machine_text(),
        &link_session(FORTY),
    )
    .unwrap();
    let micros_since = |started: u64| (scene.clock.now().as_millis() - started) * 1000;

    // Act
    let mut samples = Vec::with_capacity(PAIRS);
    for _ in 0..PAIRS {
        let started = scene.clock.now().as_millis();
        let local = client
            .call(HttpTool::Page, &local_request, &credential, &reader)
            .await;
        let local_us = micros_since(started);
        let started = scene.clock.now().as_millis();
        let remote = source
            .read_page(
                page_read(FORTY, SourcePageSelector::Newest, 20),
                CancellationToken::new(),
            )
            .await;
        let remote_us = micros_since(started);
        samples.push(match (local, remote) {
            (Ok(_), Ok(SourcePageOutcome::Page(_))) => PairedSample::Completed {
                local_us,
                remote_us,
            },
            _ => PairedSample::FailedOrTimedOut,
        });
    }
    let report = PairedTimingReport::from_samples(
        &samples,
        0,
        &BootstrapPlan {
            block_len: NonZeroUsize::new(5).unwrap(),
            resamples: NonZeroUsize::new(200).unwrap(),
            confidence: Quantile::per_mille(950).unwrap(),
            seed: 7,
        },
    )
    .unwrap();
    println!("R41 estimator only, loopback, {PAIRS} pairs, ms resolution: {report:?}");

    // Assert: every pair completed, and the report's intervals and
    // quantiles are ordered.
    assert_eq!(report.pairs, PAIRS);
    assert_eq!(report.failed_or_timed_out, 0);
    for estimate in [report.p90, report.p99] {
        assert!(estimate.lower <= estimate.upper, "{estimate:?}");
    }
    assert!(report.p90.point <= report.p99.point);
}
