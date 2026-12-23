//! V2 on a real live link: the fake Router behind the real daemon over
//! ML-DSA-65 tokio-quiche, the real gateway end and its `LinkSessionSource`,
//! and Central's session list on plain HTTP.

use agentstudio_daemon::router_read_bridge::BridgeCounters;
use agentstudio_gateway::remote::central_session_list::CentralSessionListClient;
use agentstudio_gateway::session::session_source::{
    SessionSource, SessionSourceError, SourcePageOutcome, SourcePageSelector, SourceReadError,
};
use agentstudio_gateway_contract::observation_records::{EndReason, SessionObservation};
use agentstudio_gateway_contract::session_list_wire::{ListedSession, TitleFilter};
use agentstudio_gateway_contract::session_read_wire::{DecimalPosition, HitMatch, SearchHitRef};
use agentstudio_link_quiche::{GatewayOutput, LinkClock};
use agentstudio_link_wire::{FollowEnd, PageEnd, PageRefusalReason, RouterReadTool};
use switchboard_session_calls::SearchResponse;
use tokio_util::sync::CancellationToken;

use crate::central_list_fixture::CentralListFixture;
use crate::fake_router_sessions::{item_bytes, message_item, sized_item};
use crate::live_link_scene::{
    AT_THE_BAR, BAR_ITEM_BYTES, ELSEWHERE, FORTY, LOCAL_ONLY, LiveLinkScene, OUTCOME_LIMIT,
    OVERSIZED_ITEM_BYTES, PAST_THE_BAR, QUIET, RawAnswer, page_read, watch,
};
use crate::row_oracles::{newest_page_only, revocation_cut_at_once};

/// The newest-20 page call, as the screen's raw link ask.
pub const NEWEST_TWENTY: &str = r#"{"selector":{"kind":"newest"},"limit":20,"maxBytes":491520}"#;

fn router_rows(scene: &LiveLinkScene, name: &str) -> Vec<String> {
    scene.router.items(name).iter().map(item_bytes).collect()
}

/// Waits until the Router holds `count` follows of `name` open.
pub async fn follow_open(scene: &LiveLinkScene, name: &str) {
    scene
        .router
        .wait_for("the follow after the page", |seen| {
            seen.open_follows.iter().any(|open| open == name)
        })
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_the_session_list_comes_from_central_and_nothing_crosses_the_link() {
    // Arrange: a connected link, and Central listing two sessions.
    let mut scene = LiveLinkScene::start_default().await;
    scene.connect().await;
    let listed = |id: &str, title: &str| ListedSession {
        session_state: None,
        registered_at_ms: None,
        machine_label: None,
        endpoint: None,
        workspace_id: None,
        machine_id: scene.central.machine_text(),
        session_id: id.to_owned(),
        title: title.to_owned(),
    };
    let central = CentralListFixture::start(vec![
        listed(FORTY, "parser fix"),
        listed(QUIET, "release notes"),
    ])
    .await;
    let daemon_before = scene.daemon.handle.stats();
    let gateway_before = scene.gateway.stats();

    // Act
    let reply = CentralSessionListClient::new(central.address)
        .list(
            Some(&TitleFilter::try_from("parser".to_owned()).unwrap()),
            CancellationToken::new(),
        )
        .await
        .unwrap();

    // Assert: Central answered, filtered on its side; no read reached the
    // daemon and the gateway asked the link for nothing.
    assert_eq!(reply.sessions, vec![listed(FORTY, "parser fix")]);
    assert_eq!(central.calls(), 1);
    assert_eq!(central.queries(), vec!["title=parser".to_owned()]);
    let daemon_after = scene.daemon.handle.stats();
    assert_eq!(daemon_after.reads_admitted, daemon_before.reads_admitted);
    assert_eq!(
        daemon_after.reads_refused_at_admission,
        daemon_before.reads_refused_at_admission
    );
    assert_eq!(daemon_after.follows_opened, daemon_before.follows_opened);
    assert_eq!(
        daemon_after.history_bytes_offered,
        daemon_before.history_bytes_offered
    );
    assert_eq!(
        scene.gateway.stats().remembered_page_requests,
        gateway_before.remembered_page_requests
    );
    assert!(scene.router.snapshot().calls.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_forty_messages_open_on_the_newest_twenty_then_the_live_turn() {
    // Arrange
    let mut scene = LiveLinkScene::start_default().await;
    scene.connect().await;
    let source = scene.source();
    let before = router_rows(&scene, FORTY);

    // Act: watch, then the turn arrives as live text and its saved item.
    let mut stream = source
        .observe(watch(FORTY), CancellationToken::new())
        .await
        .unwrap();
    let baseline = scene.baseline(&mut stream).await;
    follow_open(&scene, FORTY).await;
    scene.router.push_text(FORTY, 41, "hel", "lo");
    scene.router.append(FORTY, message_item(41, "hello"));
    let mut pieces = Vec::new();
    for _ in 0..2 {
        match scene.next_observation(&mut stream).await {
            SessionObservation::LivePiece { frame } => pieces.push(frame.as_str().to_owned()),
            other => panic!("the live text first: {other:?}"),
        }
    }
    let live = scene.next_live_item(&mut stream).await;

    // Assert: one page of the newest 20, byte for byte, then the turn in
    // order: its unsaved text, then its saved item once.
    newest_page_only(&baseline, &before, 20).unwrap();
    assert!(pieces[0].contains(r#""kind":"openText""#), "{}", pieces[0]);
    assert!(
        pieces[1].contains(r#""kind":"textAddition""#),
        "{}",
        pieces[1]
    );
    assert_eq!(live, item_bytes(&message_item(41, "hello")));
    let seen = scene.router.snapshot();
    let pages = seen.calls_of("page");
    assert_eq!(pages.len(), 1);
    assert!(pages[0].arguments.contains(r#""limit":20"#));
    assert!(pages[0].reader.starts_with("agentstudio-daemon-link-"));
    let follows = seen.calls_of("follow");
    assert_eq!(follows.len(), 1);
    let start: serde_json::Value = serde_json::from_str(&follows[0].arguments).unwrap();
    assert_eq!(start["start"]["kind"], "afterPage");
    assert_eq!(start["start"]["asOf"], "40");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_r16_an_item_at_384_kib_arrives_whole_on_a_page_and_live() {
    // Arrange
    let mut scene = LiveLinkScene::start_default().await;
    scene.connect().await;
    let source = scene.source();
    let on_page = item_bytes(&scene.router.items(AT_THE_BAR)[2]);
    let live_item = sized_item(4, BAR_ITEM_BYTES);

    // Act
    let page = source
        .read_page(
            page_read(AT_THE_BAR, SourcePageSelector::Newest, 20),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let mut stream = source
        .observe(watch(QUIET), CancellationToken::new())
        .await
        .unwrap();
    scene.baseline(&mut stream).await;
    follow_open(&scene, QUIET).await;
    scene.router.append(QUIET, live_item.clone());
    let live = scene.next_live_item(&mut stream).await;

    // Assert: both arrive in one piece, exactly the Router's bytes.
    let SourcePageOutcome::Page(page) = page else {
        panic!("a page: {page:?}");
    };
    let newest = page.items.last().unwrap().as_str();
    assert_eq!(newest.len(), BAR_ITEM_BYTES);
    assert_eq!(newest, on_page);
    assert_eq!(live.len(), BAR_ITEM_BYTES);
    assert_eq!(live, item_bytes(&live_item));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_r16_an_item_past_512_kib_is_refused_and_never_cut() {
    // Arrange
    let mut scene = LiveLinkScene::start_default().await;
    scene.connect().await;
    let source = scene.source();

    // Act: a page whose newest item is 600 KiB, then the same size live.
    let page = source
        .read_page(
            page_read(PAST_THE_BAR, SourcePageSelector::Newest, 20),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let mut stream = source
        .observe(watch(QUIET), CancellationToken::new())
        .await
        .unwrap();
    scene.baseline(&mut stream).await;
    follow_open(&scene, QUIET).await;
    scene
        .router
        .append(QUIET, sized_item(4, OVERSIZED_ITEM_BYTES));
    let ending = scene.next_observation(&mut stream).await;
    let link_end = scene
        .expect(
            "the follow's end, with no event before it",
            |output| match output {
                GatewayOutput::LiveEvent { frame, .. } => {
                    panic!(
                        "{} bytes of an oversized event reached the screen",
                        frame.as_bytes().len()
                    )
                }
                GatewayOutput::FollowEnded(end) => Some(*end),
                _ => None,
            },
        )
        .await;

    // Assert: the page is refused for its size with nothing of it sent, and
    // the live item ends the follow whole, never split into frames.
    match page {
        SourcePageOutcome::ItemTooLarge { needed_bytes } => {
            assert!(needed_bytes > 512 * 1024, "{needed_bytes}");
        }
        other => panic!("refused for size: {other:?}"),
    }
    assert!(
        matches!(ending, SessionObservation::Ended(EndReason::Stop)),
        "{ending:?}"
    );
    assert_eq!(link_end, FollowEnd::Stop);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_a_reader_not_admitted_is_refused_with_no_hint_and_no_router_read() {
    // Arrange: the ticket grants workspace 0 only.
    let mut scene = LiveLinkScene::start_default().await;
    scene.connect().await;

    // Act: another workspace's session, a session local to this Mac and one
    // that does not exist.
    let mut endings = Vec::new();
    for (request, name) in [(11, ELSEWHERE), (12, LOCAL_ONLY), (13, "s-missing")] {
        endings.push(
            scene
                .raw_call(request, name, RouterReadTool::Page, NEWEST_TWENTY)
                .await,
        );
    }
    let source = scene.source();
    let through_source = source
        .read_page(
            page_read(ELSEWHERE, SourcePageSelector::Newest, 20),
            CancellationToken::new(),
        )
        .await;

    // Assert: one and the same refusal for each, and the Router never read.
    for ending in &endings {
        assert!(
            matches!(
                ending,
                RawAnswer::Ended(PageEnd::Refused {
                    reason: PageRefusalReason::NotAdmitted
                })
            ),
            "{ending:?}"
        );
    }
    assert!(matches!(
        through_source,
        Err(SourceReadError::Source(SessionSourceError::Denied))
    ));
    assert!(scene.router.snapshot().calls.is_empty());
    assert_eq!(
        BridgeCounters::read(&scene.daemon.counters.page_reads_started),
        0
    );
    assert_eq!(scene.daemon.handle.stats().reads_refused_at_admission, 4);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_search_over_the_link_finds_hits_and_reads_around_one() {
    // Arrange
    let mut scene = LiveLinkScene::start_default().await;
    scene.connect().await;
    let source = scene.source();

    // Act: the search is a Router call asked straight on the link (the
    // gateway's source answers search `Unavailable`: Router hits carry no
    // depth or cut); the page around its hit goes through the source.
    let search = scene
        .raw_call(
            1_000_001,
            FORTY,
            RouterReadTool::Search,
            r#"{"selector":{"kind":"words","words":"message 7"},"limit":10}"#,
        )
        .await;
    let SearchResponse::Ok { body } = serde_json::from_str(&search.reply()).unwrap() else {
        panic!("a search body");
    };
    let hit = &body.hits[0].hit;
    let around = source
        .read_page(
            page_read(
                FORTY,
                SourcePageSelector::Around {
                    hit: SearchHitRef {
                        history_id: hit.history_id.to_string(),
                        item_id: hit.item_id.as_str().to_owned(),
                        place: DecimalPosition(hit.place.get()),
                        revision: DecimalPosition(hit.revision.get()),
                    },
                },
                5,
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap();

    // Assert: one hit, in the granted session only (workspace 1's matching
    // item is filtered by the Router), and the page around it holds it.
    assert_eq!(body.hits.len(), 1);
    assert_eq!(body.hits[0].address.session_id.as_str(), FORTY);
    assert_eq!(hit.item_id.as_str(), "item-0007");
    let SourcePageOutcome::Page(page) = around else {
        panic!("a page around the hit: {around:?}");
    };
    assert_eq!(page.hit, Some(HitMatch::Unchanged));
    let rows = router_rows(&scene, FORTY);
    let shown: Vec<&str> = page.items.iter().map(|item| item.as_str()).collect();
    assert_eq!(
        shown,
        rows[4..9].iter().map(String::as_str).collect::<Vec<_>>()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_cancelling_a_held_page_aborts_the_routers_read() {
    // Arrange: the Router holds every page until told.
    let mut scene = LiveLinkScene::start_default().await;
    scene.connect().await;
    let source = scene.source();
    scene.router.hold_pages(true);
    let cancellation = CancellationToken::new();

    // Act: cancel once the Router holds the read.
    let read = source.read_page(
        page_read(FORTY, SourcePageSelector::Newest, 20),
        cancellation.clone(),
    );
    let cancel = async {
        scene
            .router
            .wait_for("the held page", |seen| seen.holding_pages == 1)
            .await;
        cancellation.cancel();
    };
    let (outcome, ()) = tokio::join!(read, cancel);
    scene
        .router
        .wait_for("the Router saw its reader go", |seen| {
            seen.dropped_calls == 1
        })
        .await;

    // Assert: the screen's read ended cancelled, and the daemon stopped the
    // Router read, whose connection the Router saw close unanswered.
    assert!(
        matches!(outcome, Err(SourceReadError::Cancelled)),
        "{outcome:?}"
    );
    assert_eq!(
        BridgeCounters::read(&scene.daemon.counters.page_reads_started),
        1
    );
    assert_eq!(
        BridgeCounters::read(&scene.daemon.counters.page_reads_cancelled),
        1
    );
    let seen = scene.router.snapshot();
    assert!(
        seen.calls_of("page").is_empty(),
        "the held page was never answered"
    );
    assert_eq!(seen.dropped_calls, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_r54_a_pushed_revocation_ends_the_follow_not_admitted() {
    // Arrange: watching, with one live item already shown.
    let mut scene = LiveLinkScene::start_default().await;
    scene.connect().await;
    let source = scene.source();
    let mut stream = source
        .observe(watch(FORTY), CancellationToken::new())
        .await
        .unwrap();
    scene.baseline(&mut stream).await;
    follow_open(&scene, FORTY).await;
    scene.router.append(FORTY, message_item(41, "before"));
    scene.next_live_item(&mut stream).await;
    let pages_before = scene.router.snapshot().calls_of("page").len();

    // Act: Central's feed pushes the revocation.
    scene.revoke_workspace(true);
    let first_after = scene.next_observation(&mut stream).await;
    let next_read = source
        .read_page(
            page_read(FORTY, SourcePageSelector::Newest, 20),
            CancellationToken::new(),
        )
        .await;

    // Assert: not admitted at once, distinct from stop and lost; the next
    // read is refused by the daemon before any Router read.
    revocation_cut_at_once(&first_after).unwrap();
    assert!(matches!(
        next_read,
        Err(SourceReadError::Source(SessionSourceError::Denied))
    ));
    assert_eq!(scene.router.snapshot().calls_of("page").len(), pages_before);
    assert!(scene.daemon.handle.stats().reads_cut_at_release >= 1);
    // The revoked follow's upstream Router follow is cancelled too (M10, R54).
    upstream_follow_gone(&scene).await;
}

/// Waits until the Router saw its one follow's connection go with nothing left open, then
/// checks the daemon cancelled that follow itself rather than the Router ending it.
async fn upstream_follow_gone(scene: &LiveLinkScene) {
    scene
        .router
        .wait_for("the follow's connection go", |seen| {
            seen.follows_dropped == 1 && seen.open_follows.is_empty()
        })
        .await;
    assert_eq!(
        BridgeCounters::read(&scene.daemon.counters.follows_cancelled),
        1
    );
    let seen = scene.router.snapshot();
    assert_eq!(seen.follows_dropped, 1);
    assert!(seen.open_follows.is_empty(), "{:?}", seen.open_follows);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r6_dropping_a_watch_stops_the_routers_follow() {
    // Arrange: watching, with one live item already shown.
    let mut scene = LiveLinkScene::start_default().await;
    scene.connect().await;
    let source = scene.source();
    let mut stream = source
        .observe(watch(FORTY), CancellationToken::new())
        .await
        .unwrap();
    scene.baseline(&mut stream).await;
    follow_open(&scene, FORTY).await;
    scene.router.append(FORTY, message_item(41, "before"));
    scene.next_live_item(&mut stream).await;

    // Act: the screen lets go of the watch.
    drop(stream);

    // Assert: every hop stops; the Router's follow is gone and nothing else was read.
    upstream_follow_gone(&scene).await;
    assert_eq!(scene.router.snapshot().calls_of("follow").len(), 1);
    link_still_up(&scene, &*source).await;
}

/// The watch closed on its own, not because the link went: a page read on the same
/// connection still answers. On a link that lost its connection the read waits for a
/// re-dial, so the scene's guard clock bounds it and a hang fails.
async fn link_still_up(scene: &LiveLinkScene, source: &impl SessionSource) {
    let guard = scene
        .guard
        .sleep_until(scene.guard.now().after(OUTCOME_LIMIT));
    let page = tokio::select! {
        page = source.read_page(
            page_read(FORTY, SourcePageSelector::Newest, 20),
            CancellationToken::new(),
        ) => page,
        () = guard => panic!("the page read after the watch closed never answered"),
    };
    assert!(
        matches!(page, Ok(SourcePageOutcome::Page(_))),
        "the link is still up: {page:?}"
    );
    assert_eq!(
        BridgeCounters::read(&scene.daemon.counters.follows_cancelled),
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r6_cancelling_a_watch_ends_it_cancelled_and_stops_the_routers_follow() {
    // Arrange: watching, with one live item already shown.
    let mut scene = LiveLinkScene::start_default().await;
    scene.connect().await;
    let source = scene.source();
    let cancellation = CancellationToken::new();
    let mut stream = source
        .observe(watch(FORTY), cancellation.clone())
        .await
        .unwrap();
    scene.baseline(&mut stream).await;
    follow_open(&scene, FORTY).await;
    scene.router.append(FORTY, message_item(41, "before"));
    scene.next_live_item(&mut stream).await;

    // Act: the screen cancels the watch.
    cancellation.cancel();
    let ending = scene.next_observation(&mut stream).await;

    // Assert
    assert!(
        matches!(ending, SessionObservation::Ended(EndReason::Cancelled)),
        "{ending:?}"
    );
    upstream_follow_gone(&scene).await;
    link_still_up(&scene, &*source).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r6_watching_the_same_session_again_stops_only_the_old_routers_follow() {
    // Arrange: watching, with the Router's follow open.
    let mut scene = LiveLinkScene::start_default().await;
    scene.connect().await;
    let source = scene.source();
    let mut first = source
        .observe(watch(FORTY), CancellationToken::new())
        .await
        .unwrap();
    scene.baseline(&mut first).await;
    follow_open(&scene, FORTY).await;

    // Act: the screen watches the same session again, then a turn arrives.
    let mut second = source
        .observe(watch(FORTY), CancellationToken::new())
        .await
        .unwrap();
    scene.baseline(&mut second).await;
    let replaced = scene.next_observation(&mut first).await;
    scene
        .router
        .wait_for("the old follow go and the new one open", |seen| {
            seen.calls_of("follow").len() == 2
                && seen.follows_dropped == 1
                && seen.open_follows == [FORTY]
        })
        .await;
    scene.router.append(FORTY, message_item(41, "after"));
    let live = scene.next_live_item(&mut second).await;

    // Assert: the old watch closed and only its Router follow was cancelled;
    // the new watch's Router follow stays open and delivers.
    assert!(
        matches!(replaced, SessionObservation::Ended(EndReason::Closed)),
        "{replaced:?}"
    );
    assert_eq!(live, item_bytes(&message_item(41, "after")));
    assert_eq!(
        BridgeCounters::read(&scene.daemon.counters.follows_started),
        2
    );
    assert_eq!(
        BridgeCounters::read(&scene.daemon.counters.follows_cancelled),
        1
    );
    assert_eq!(scene.router.snapshot().open_follows, [FORTY]);
}
