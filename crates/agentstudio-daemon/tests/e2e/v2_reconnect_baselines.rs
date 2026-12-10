//! V2 cases 3, 13, 15 and 16: a cut link ends the screen's follow as `lost`,
//! and after the reconnect the screen reads a fresh witnessed baseline at the
//! newest cut; never a resume from a position held before the loss.
//!
//! Re-dialling and re-baselining belong to the caller of `LinkSessionSource`
//! (the gateway has no `--remote-link` mode yet), so case 13's wrong builds
//! are that caller's reconnect policy: resuming from the pre-loss witness or
//! from the daemon's position, keeping the rows shown before the loss.

use agentstudio_gateway::session::session_source::{
    SessionSource, SourcePageOutcome, SourcePageSelector,
};
use agentstudio_gateway_contract::observation_records::{
    EndReason, RawRouterItem, SessionObservation,
};
use agentstudio_gateway_contract::session_read_wire::{
    DecimalPosition, PageEdge, StartAgainReason,
};
use tokio_util::sync::CancellationToken;

use crate::fake_router_sessions::{item_bytes, message_item};
use crate::live_link_scene::{FORTY, LiveLinkScene, page_read, watch};
use crate::row_oracles::{every_row_once_through_newest, frame_item};
use crate::v2_live_link::follow_open;

/// How the screen carries on after a reconnect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReconnectPolicy {
    /// A new observation: the newest page, then live after its cut.
    FreshBaseline,
    /// Keep the rows and follow on from the cut witnessed before the loss.
    ResumeFromPreLossWitness,
    /// Keep the rows and follow on from where the daemon's session is now.
    ResumeFromDaemonPosition,
}

/// What the screen holds after the run, and the Router's items.
struct ReconnectRun {
    rows: Vec<String>,
    router: Vec<String>,
}

/// Watches the 40-message session, shows two live items, loses the link,
/// lets the Router save two more during the outage, reconnects, carries on
/// by `policy` and shows one more live item.
async fn reconnect_with(policy: ReconnectPolicy) -> ReconnectRun {
    let mut scene = LiveLinkScene::start_default().await;
    scene.connect().await;
    let source = scene.source();
    let mut stream = source
        .observe(watch(FORTY), CancellationToken::new())
        .await
        .unwrap();
    let mut rows = scene.baseline(&mut stream).await;
    follow_open(&scene, FORTY).await;
    for order in [41, 42] {
        scene
            .router
            .append(FORTY, message_item(order, "before the loss"));
        rows.push(scene.next_live_item(&mut stream).await);
    }
    scene.cut_link().await;
    let ending = scene.next_observation(&mut stream).await;
    assert!(
        matches!(ending, SessionObservation::Ended(EndReason::Lost)),
        "{ending:?}"
    );
    drop(stream);
    for order in [43, 44] {
        scene
            .router
            .append(FORTY, message_item(order, "during the outage"));
    }
    scene.connect().await;
    match policy {
        ReconnectPolicy::FreshBaseline => {
            let mut stream = source
                .observe(watch(FORTY), CancellationToken::new())
                .await
                .unwrap();
            rows = scene.baseline(&mut stream).await;
            scene
                .router
                .wait_for("the new follow", |seen| seen.calls_of("follow").len() == 2)
                .await;
            scene.router.append(FORTY, message_item(45, "after"));
            rows.push(scene.next_live_item(&mut stream).await);
        }
        ReconnectPolicy::ResumeFromPreLossWitness | ReconnectPolicy::ResumeFromDaemonPosition => {
            // A page on the new connection gives the daemon its place; the
            // screen keeps its old rows and shows nothing of the page.
            source
                .read_page(
                    page_read(FORTY, SourcePageSelector::Newest, 20),
                    CancellationToken::new(),
                )
                .await
                .unwrap();
            while scene.tap.try_recv().is_ok() {}
            let after = if policy == ReconnectPolicy::ResumeFromPreLossWitness {
                40
            } else {
                44
            };
            scene.open_follow(FORTY, after);
            scene
                .router
                .wait_for("the resumed follow", |seen| {
                    seen.calls_of("follow").len() == 2
                })
                .await;
            scene.router.append(FORTY, message_item(45, "after"));
            loop {
                let (event, frame) = scene.next_live_event().await;
                rows.push(frame_item(&frame));
                if event == 45 {
                    break;
                }
            }
        }
    }
    let router = scene.router.items(FORTY).iter().map(item_bytes).collect();
    ReconnectRun { rows, router }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_a_cut_link_ends_lost_and_a_reconnect_reads_a_new_baseline() {
    // Arrange, Act: watch, lose the link, reconnect with a new observation.
    let run = reconnect_with(ReconnectPolicy::FreshBaseline).await;

    // Assert (the `lost` ending is checked in the run): the new baseline is
    // the newest 20 at the new cut, then live, each row once.
    every_row_once_through_newest(&run.rows, &run.router).unwrap();
    assert_eq!(run.rows.len(), 21);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_case_15_writes_during_the_outage_appear_once_after_reconnect() {
    // Arrange, Act
    let run = reconnect_with(ReconnectPolicy::FreshBaseline).await;

    // Assert: the two items saved while the link was down are each shown once.
    for order in [43, 44] {
        let item = &run.router[order - 1];
        assert_eq!(
            run.rows.iter().filter(|row| *row == item).count(),
            1,
            "item {order}"
        );
    }
    every_row_once_through_newest(&run.rows, &run.router).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_case_13_wrong_build_resuming_from_the_pre_loss_witness_repeats_rows() {
    // Arrange, Act
    let run = reconnect_with(ReconnectPolicy::ResumeFromPreLossWitness).await;

    // Assert: the oracle the fresh baseline passes catches the repeat.
    let verdict = every_row_once_through_newest(&run.rows, &run.router);
    assert!(
        verdict
            .as_ref()
            .is_err_and(|why| why.contains("shown again")),
        "{verdict:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_case_13_wrong_build_resuming_from_the_daemon_position_misses_rows() {
    // Arrange, Act
    let run = reconnect_with(ReconnectPolicy::ResumeFromDaemonPosition).await;

    // Assert: the outage's items are missing, and the oracle says so.
    let verdict = every_row_once_through_newest(&run.rows, &run.router);
    assert!(
        verdict.as_ref().is_err_and(|why| why.contains("missing")),
        "{verdict:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_case_16_older_pages_from_before_the_cut_are_dropped_and_read_again() {
    // Arrange: the newest page and the page older than it, before the cut.
    let mut scene = LiveLinkScene::start_default().await;
    scene.connect().await;
    let source = scene.source();
    let read =
        |selector| source.read_page(page_read(FORTY, selector, 20), CancellationToken::new());
    let SourcePageOutcome::Page(newest) = read(SourcePageSelector::Newest).await.unwrap() else {
        panic!("the newest page");
    };
    let PageEdge::More { from } = newest.older else {
        panic!("older items before the newest page");
    };
    let older_than = |pin_id: &str| SourcePageSelector::OlderThan {
        pin_id: pin_id.to_owned(),
        before: DecimalPosition(from.0),
    };
    let SourcePageOutcome::Page(older) = read(older_than(&newest.pin_id)).await.unwrap() else {
        panic!("the older page");
    };

    // Act: cut and reconnect, then scroll with the old pin and with a new one.
    scene.cut_link().await;
    scene.connect().await;
    let with_old_pin = read(older_than(&newest.pin_id)).await;
    let SourcePageOutcome::Page(renewed) = read(SourcePageSelector::Newest).await.unwrap() else {
        panic!("the new baseline");
    };
    let SourcePageOutcome::Page(reread) = read(older_than(&renewed.pin_id)).await.unwrap() else {
        panic!("the older page read again");
    };

    // Assert: the old pin is not carried across the loss (the screen starts
    // again), and the older page read under the new pin is the same bytes.
    assert!(
        matches!(
            with_old_pin,
            Ok(SourcePageOutcome::StartAgain(StartAgainReason::PinExpired))
        ),
        "{with_old_pin:?}"
    );
    assert_ne!(renewed.pin_id, newest.pin_id);
    let bytes = |items: &[RawRouterItem]| {
        items
            .iter()
            .map(|item| item.as_str().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(bytes(&reread.items), bytes(&older.items));
    assert_eq!(older.items.len(), 20);
}
