//! The Lead's proof addendum on the live link: R2 (no Central call on any
//! read, a local-only session refused, the Router refusing on its own), R7
//! (live keeps flowing while a 384 KiB page is in flight, and a session
//! nobody watches stays quiet), and the wrong builds for whole-history pages
//! and a revocation the daemon never heard of (R54).

use agentstudio_daemon::router_read_bridge::BridgeCounters;
use agentstudio_gateway::session::session_source::{
    SessionSource, SessionSourceError, SourcePageOutcome, SourcePageSelector, SourceReadError,
};
use agentstudio_gateway_contract::observation_records::SessionObservation;
use agentstudio_gateway_contract::session_list_wire::ListedSession;
use agentstudio_link_quiche::GatewayOutput;
use agentstudio_link_wire::{PageEnd, PageRefusalReason, RouterReadTool};
use tokio_util::sync::CancellationToken;

use crate::central_list_fixture::CentralListFixture;
use crate::central_ticket_fixture::workspace;
use crate::fake_router_sessions::{item_bytes, message_item};
use crate::fake_session_router::RouterFaults;
use crate::live_link_scene::{
    AT_THE_BAR, BAR_ITEM_BYTES, ELSEWHERE, FORTY, LOCAL_ONLY, LiveLinkScene, QUIET, RawAnswer,
    SceneClock, page_read, watch,
};
use crate::row_oracles::{newest_page_only, revocation_cut_at_once};
use crate::v2_live_link::{NEWEST_TWENTY, follow_open};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r54_a_revocation_cuts_a_search_in_flight_and_releases_none_of_it() {
    // Arrange: a search the Router holds before it answers.
    let mut scene = LiveLinkScene::start_default().await;
    scene.connect().await;
    scene.router.hold_searches(true);
    scene.ask_raw(
        7,
        FORTY,
        RouterReadTool::Search,
        r#"{"selector":{"kind":"words","words":"message 7"},"limit":10}"#,
    );
    scene
        .router
        .wait_for("the held search", |seen| seen.holding_searches == 1)
        .await;

    // Act: Central's feed revokes the ticket's workspace, then the Router
    // would answer if anything still waited for it.
    scene.revoke_workspace(true);
    scene
        .router
        .wait_for("the search's connection go", |seen| seen.dropped_calls == 1)
        .await;
    scene.router.hold_searches(false);
    let answer = scene.raw_answer(7).await;

    // Assert: cut at release, nothing of it published, and the daemon
    // stopped the Router's search, which was never answered.
    assert!(matches!(answer, RawAnswer::Ended(_)), "{answer:?}");
    assert!(
        !matches!(answer, RawAnswer::Ended(PageEnd::Answered { .. })),
        "{answer:?}"
    );
    assert_eq!(scene.daemon.handle.stats().reads_cut_at_release, 1);
    assert_eq!(
        BridgeCounters::read(&scene.daemon.counters.page_reads_cancelled),
        1
    );
    let seen = scene.router.snapshot();
    assert!(seen.calls_of("search").is_empty(), "never answered");
    assert_eq!(seen.dropped_calls, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_reads_call_no_central_and_the_router_refuses_on_its_own() {
    // Arrange: Central is up with its list; the link is connected.
    let mut scene = LiveLinkScene::start_default().await;
    let central = CentralListFixture::start(vec![ListedSession {
        session_state: None,
        registered_at_ms: None,
        machine_label: None,
        endpoint: None,
        workspace_id: None,
        machine_id: scene.central.machine_text(),
        session_id: FORTY.to_owned(),
        title: "parser fix".to_owned(),
    }])
    .await;
    scene.connect().await;

    // Act: an admitted page, a search, a local-only session, then a page
    // after the Router alone moved its own fence past the ticket.
    let admitted = scene
        .raw_call(1, FORTY, RouterReadTool::Page, NEWEST_TWENTY)
        .await;
    scene
        .raw_call(
            2,
            FORTY,
            RouterReadTool::Search,
            r#"{"selector":{"kind":"words","words":"message"},"limit":5}"#,
        )
        .await;
    let local_only = scene
        .raw_call(3, LOCAL_ONLY, RouterReadTool::Page, NEWEST_TWENTY)
        .await;
    let daemon_refusal = scene
        .raw_call(4, ELSEWHERE, RouterReadTool::Page, NEWEST_TWENTY)
        .await;
    let person = scene.central.persons[0];
    scene.router.update_fence(|fence| {
        fence
            .workspace_auth_epochs
            .insert((person, workspace(0)), 2);
    });
    let router_refusal = scene
        .raw_call(5, FORTY, RouterReadTool::Page, NEWEST_TWENTY)
        .await;

    // Assert: no read called Central; the Router's own refusal reaches the
    // screen as the very same refusal the daemon gives, with nothing added.
    assert!(matches!(admitted, RawAnswer::Page(_)), "{admitted:?}");
    assert_eq!(central.calls(), 0);
    let not_admitted = |answer: &RawAnswer| {
        matches!(
            answer,
            RawAnswer::Ended(PageEnd::Refused {
                reason: PageRefusalReason::NotAdmitted
            })
        )
    };
    assert!(not_admitted(&local_only), "{local_only:?}");
    assert!(not_admitted(&daemon_refusal), "{daemon_refusal:?}");
    assert!(not_admitted(&router_refusal), "{router_refusal:?}");
    let seen = scene.router.snapshot();
    let pages = seen.calls_of("page");
    assert_eq!(pages.len(), 2, "the daemon refused two before the Router");
    assert!(pages[0].admitted);
    assert!(!pages[1].admitted, "the Router verified the ticket itself");
    assert_eq!(pages[1].session_id.as_deref(), Some(FORTY));
    assert!(
        seen.calls
            .iter()
            .all(|call| call.session_id.as_deref() != Some(LOCAL_ONLY))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r7_live_arrives_while_a_384_kib_page_is_in_flight_and_a_quiet_session_stays_quiet() {
    // Arrange: watching the 40-message session; the Router holds pages.
    let mut scene = LiveLinkScene::start_default().await;
    scene.connect().await;
    let source = scene.source();
    let mut stream = source
        .observe(watch(FORTY), CancellationToken::new())
        .await
        .unwrap();
    scene.baseline(&mut stream).await;
    follow_open(&scene, FORTY).await;
    scene.router.hold_pages(true);
    let bar_item = item_bytes(&scene.router.items(AT_THE_BAR)[2]);

    // Act: the 384 KiB page is asked and held in flight; meanwhile the
    // quiet session saves an item, then the watched one does.
    let page = source.read_page(
        page_read(AT_THE_BAR, SourcePageSelector::Newest, 20),
        CancellationToken::new(),
    );
    let live_while_held = async {
        scene
            .router
            .wait_for("the held page", |seen| seen.holding_pages == 1)
            .await;
        scene
            .router
            .append(QUIET, message_item(4, "nobody watches"));
        scene
            .router
            .append(FORTY, message_item(41, "while the page is held"));
        let live = scene.next_live_item(&mut stream).await;
        let still_held = scene.router.snapshot().holding_pages == 1;
        scene.router.hold_pages(false);
        (live, still_held)
    };
    let (page, (live, still_held)) = tokio::join!(page, live_while_held);
    let mut live_events = Vec::new();
    while let Ok(output) = scene.tap.try_recv() {
        if let GatewayOutput::LiveEvent { frame, .. } = output {
            live_events.push(String::from_utf8(frame.as_bytes().to_vec()).unwrap());
        }
    }

    // Assert: the live item reached the screen while the page was held,
    // the page then arrived whole, and nothing of the quiet session crossed.
    assert!(still_held);
    assert_eq!(
        live,
        item_bytes(&message_item(41, "while the page is held"))
    );
    let SourcePageOutcome::Page(page) = page.unwrap() else {
        panic!("the held page");
    };
    assert_eq!(page.items.last().unwrap().as_str(), bar_item);
    assert_eq!(page.items.last().unwrap().as_str().len(), BAR_ITEM_BYTES);
    assert_eq!(live_events.len(), 1);
    assert!(
        live_events
            .iter()
            .all(|frame| !frame.contains("nobody watches"))
    );
    let follows = scene.router.snapshot();
    assert!(
        follows
            .calls_of("follow")
            .iter()
            .all(|call| call.session_id.as_deref() == Some(FORTY))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_wrong_build_whole_history_pages_fail_the_newest_page_oracle() {
    // Arrange: a read path that sends the whole history for one page.
    let faults = RouterFaults {
        whole_history_pages: true,
        ..RouterFaults::default()
    };
    let mut scene = LiveLinkScene::start(faults, SceneClock::Manual).await;
    scene.connect().await;
    let source = scene.source();
    let router: Vec<String> = scene.router.items(FORTY).iter().map(item_bytes).collect();

    // Act
    let mut stream = source
        .observe(watch(FORTY), CancellationToken::new())
        .await
        .unwrap();
    let baseline = scene.baseline(&mut stream).await;

    // Assert: the oracle the right build passes catches the extra history.
    let verdict = newest_page_only(&baseline, &router, 20);
    assert!(
        verdict
            .as_ref()
            .is_err_and(|why| why.contains("held 40 items")),
        "{verdict:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r54_wrong_build_a_revocation_only_the_router_hears_fails_the_cut_oracle() {
    // Arrange: watching, with one live item shown.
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

    // Act: the push reaches the Router but not the daemon's authority, and
    // the session saves another item on the follow already open.
    scene.revoke_workspace(false);
    scene.router.append(FORTY, message_item(42, "after"));
    let first_after = scene.next_observation(&mut stream).await;

    // Assert: the open follow was not cut, and the R54 oracle says so.
    assert!(
        matches!(first_after, SessionObservation::Live { .. }),
        "{first_after:?}"
    );
    let verdict = revocation_cut_at_once(&first_after);
    assert!(verdict.is_err(), "{verdict:?}");
    let next_read = source
        .read_page(
            page_read(FORTY, SourcePageSelector::Newest, 20),
            CancellationToken::new(),
        )
        .await;
    assert!(matches!(
        next_read,
        Err(SourceReadError::Source(SessionSourceError::Denied))
    ));
}
