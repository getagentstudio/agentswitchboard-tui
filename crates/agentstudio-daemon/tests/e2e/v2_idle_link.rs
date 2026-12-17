//! V2 at the link when nothing happens, and when the link is gone.
//!
//! A watch on a quiet session: the Router's follow after a page sends nothing
//! until the session has a new event, so an open follow may carry no frame
//! for as long as nobody writes; the link must keep it, and the event that
//! comes later must reach the screen.
//!
//! A lost link: nothing dials again on its own, so the read waiting on it
//! and every read, inspect and search after it fail at once as unavailable.

use std::time::Duration;

use agentstudio_gateway::session::session_source::{
    SessionSource, SessionSourceError, SourcePageSelector, SourceReadError, SourceSearchRequest,
};
use agentstudio_gateway_contract::session_contract::InspectArguments;
use agentstudio_link_core::FollowEffect;
use agentstudio_link_quiche::GatewayOutput;
use agentstudio_link_wire::RouterReadTool;
use agentstudio_link_wire::wire_limits::FOLLOW_FIRST_FRAME_LIMIT;
use futures_util::FutureExt;
use tokio_util::sync::CancellationToken;

use crate::fake_router_sessions::message_item;
use crate::live_link_scene::{FORTY, LiveLinkScene, QUIET, page_read, target};
use crate::v2_live_link::{NEWEST_TWENTY, follow_open};

/// What the link did first once the quiet stretch was over.
#[derive(Debug, PartialEq, Eq)]
enum AfterQuiet {
    LiveEvent(u64),
    AttemptSilent,
    ConnectionLost,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_an_open_follow_on_a_quiet_session_outlives_the_first_frame_limit() {
    // Arrange: the screen holds QUIET's newest page and follows after it; the Router
    // has the follow open and nothing to send.
    let mut scene = LiveLinkScene::start_default().await;
    scene.connect().await;
    let reply: serde_json::Value = serde_json::from_str(
        &scene
            .raw_call(1, QUIET, RouterReadTool::Page, NEWEST_TWENTY)
            .await
            .reply(),
    )
    .unwrap();
    let as_of: u64 = reply["body"]["asOf"].as_str().unwrap().parse().unwrap();
    scene.open_follow(QUIET, as_of);
    follow_open(&scene, QUIET).await;
    // Receipt barrier: the Router holds the follow, so its ask has left the
    // gateway; a page answered now reaches the gateway in packets read after
    // that, so the gateway has heard the far end before the clock moves.
    let packet_reads_before = scene.gateway.stats().packet_reads;
    scene
        .raw_call(2, QUIET, RouterReadTool::Page, NEWEST_TWENTY)
        .await
        .reply();
    assert!(scene.gateway.stats().packet_reads > packet_reads_before);

    // Act: the session stays quiet past the first-frame limit, then gets an event.
    scene.advance(FOLLOW_FIRST_FRAME_LIMIT + Duration::from_secs(1));
    scene
        .router
        .append(QUIET, message_item(as_of + 1, "after the quiet"));
    let after_quiet = scene
        .expect("the link's next step", |output| match output {
            GatewayOutput::LiveEvent { event, .. } => Some(AfterQuiet::LiveEvent(event.0)),
            GatewayOutput::Follow(FollowEffect::AttemptSilent) => Some(AfterQuiet::AttemptSilent),
            GatewayOutput::ConnectionLost { .. } => Some(AfterQuiet::ConnectionLost),
            _ => None,
        })
        .await;

    // Assert: the quiet follow was kept, and the later event reached the screen.
    assert_eq!(after_quiet, AfterQuiet::LiveEvent(as_of + 1));
}

fn unavailable_read<T: std::fmt::Debug>(outcome: &Result<T, SourceReadError>) -> bool {
    matches!(
        outcome,
        Err(SourceReadError::Source(SessionSourceError::Unavailable))
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_a_lost_link_fails_the_waiting_read_and_every_later_read_inspect_and_search_at_once() {
    // Arrange: the Router holds every page, so a read waits on the link.
    let mut scene = LiveLinkScene::start_default().await;
    scene.connect().await;
    let source = scene.source();
    scene.router.hold_pages(true);

    // Act: the gateway gives up the connection while the read waits; then a read, an
    // inspect and a search, each polled once (one still waiting would be `None`).
    let waiting = source.read_page(
        page_read(FORTY, SourcePageSelector::Newest, 20),
        CancellationToken::new(),
    );
    let cut = async {
        scene
            .router
            .wait_for("the held page", |seen| seen.holding_pages == 1)
            .await;
        scene.cut_link().await;
    };
    let (waiting, ()) = tokio::join!(waiting, cut);
    let later_read = source
        .read_page(
            page_read(FORTY, SourcePageSelector::Newest, 20),
            CancellationToken::new(),
        )
        .now_or_never();
    let later_inspect = source
        .inspect(InspectArguments {
            target: target(FORTY),
        })
        .now_or_never();
    let later_search = source
        .search(
            SourceSearchRequest {
                endpoint: target(FORTY).endpoint,
                words: "message".to_owned().try_into().unwrap(),
                limit: 10,
            },
            CancellationToken::new(),
        )
        .now_or_never();

    // Assert
    assert!(unavailable_read(&waiting), "{waiting:?}");
    assert!(
        later_read.as_ref().is_some_and(unavailable_read),
        "{later_read:?}"
    );
    assert!(
        matches!(later_inspect, Some(Err(SessionSourceError::Unavailable))),
        "{later_inspect:?}"
    );
    assert!(
        later_search.as_ref().is_some_and(unavailable_read),
        "{later_search:?}"
    );
}
