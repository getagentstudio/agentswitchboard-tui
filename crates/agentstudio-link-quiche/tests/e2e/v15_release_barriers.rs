//! V15 and pq-cryptography R4/V3's release barrier on real sockets: every
//! authority floor, alone, cuts a quiet open follow (no further event, no
//! refresh) and refuses the next read at admission; ticket expiry cuts on
//! the injected clock's own wake at exactly `expires_at`; and output the
//! daemon had already prepared but the transport had not yet taken (a page
//! at a full window, a follow event partway through a frame) never leaves
//! once the authority changes. The gateway keeps its connection open
//! throughout, so these are the daemon's own enforcement.

use agentstudio_link_core::AuthorityFeedEpoch;
use agentstudio_link_quiche::{GatewayCommand, GatewayOutput, NegativeControls};
use agentstudio_link_wire::wire_limits::STREAM_WINDOW_BYTES;
use agentstudio_link_wire::{FollowEnd, PageEnd, PageFailureReason, PageRefusalReason, RequestId};
use uuid::Uuid;

use crate::v15_harness::{TICKET_TTL_MS, v7_bytes, workspace};
use crate::v15_scene::{Scene, router};

/// A floor change the authority feed pushes.
type FenceChange = fn(&Scene);

/// One change against a quiet open follow: it ends at once with no further
/// event, and the next read is refused at admission without a Router read.
/// A revocation (a floor or key moved past the grant) ends it as not
/// admitted (R54); a feed that is unavailable or restarted ends it as over.
async fn a_change_cuts_the_quiet_follow(change: FenceChange, expected: FollowEnd) {
    let mut scene = Scene::start(router(), NegativeControls::none()).await;
    scene.connected().await;
    scene.following().await;

    change(&scene);
    let ended = scene
        .gateway
        .expect("the follow's ending", |output| match output {
            GatewayOutput::FollowEnded(end) => Some(*end),
            _ => None,
        })
        .await;
    let end = scene.gateway.page_end(5, "s-granted").await;

    assert_eq!(ended, expected);
    assert_eq!(
        end,
        PageEnd::Refused {
            reason: PageRefusalReason::NotAdmitted
        }
    );
    assert_eq!(scene.daemon.handle.stats().reads_cut_at_release, 1);
    assert!(scene.daemon.router.lock().unwrap().page_reads.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_an_organization_revision_advance_cuts_the_quiet_follow() {
    a_change_cuts_the_quiet_follow(
        |scene| {
            scene
                .daemon
                .update_fences(|fence| fence.organization_revision = Some(2));
        },
        FollowEnd::NotAdmitted,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_a_person_revision_advance_cuts_the_quiet_follow() {
    a_change_cuts_the_quiet_follow(
        |scene| {
            let person = scene.central.persons[0];
            scene.daemon.update_fences(|fence| {
                fence.person_revisions.insert(person, 2);
            });
        },
        FollowEnd::NotAdmitted,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_a_workspace_auth_epoch_advance_cuts_the_quiet_follow() {
    a_change_cuts_the_quiet_follow(
        |scene| {
            let person = scene.central.persons[0];
            scene.daemon.update_fences(|fence| {
                fence
                    .workspace_auth_epochs
                    .insert((person, workspace(0)), 2);
            });
        },
        FollowEnd::NotAdmitted,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_an_allowance_generation_advance_cuts_the_quiet_follow() {
    a_change_cuts_the_quiet_follow(
        |scene| {
            scene.daemon.update_fences(|fence| {
                fence.allowance_generations.insert(workspace(0), 2);
            });
        },
        FollowEnd::NotAdmitted,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_a_revoked_kid_cuts_the_quiet_follow() {
    a_change_cuts_the_quiet_follow(
        |scene| {
            let kid = scene.central.kid;
            scene.daemon.update_fences(|fence| {
                fence.removed_kids.insert(kid);
            });
        },
        FollowEnd::NotAdmitted,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_the_authority_feed_going_unavailable_cuts_the_quiet_follow() {
    a_change_cuts_the_quiet_follow(
        |scene| {
            scene.daemon.update_fences(|fence| fence.feed_epoch = None);
        },
        FollowEnd::Stop,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_a_new_authority_feed_epoch_cuts_the_quiet_follow() {
    a_change_cuts_the_quiet_follow(
        |scene| {
            let restarted = AuthorityFeedEpoch::new(Uuid::from_bytes(v7_bytes(0x71, 1)));
            scene
                .daemon
                .update_fences(|fence| fence.feed_epoch = restarted);
        },
        FollowEnd::Stop,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_ticket_expiry_cuts_the_quiet_follow_on_the_clocks_own_wake() {
    let mut scene = Scene::start(router(), NegativeControls::none()).await;
    scene.connected().await;
    scene.following().await;

    // One millisecond before expiry the follow still carries events.
    scene.advance(TICKET_TTL_MS - 1);
    scene.daemon.live("s-granted", 2, 8);
    scene.gateway.live_reached(2).await;
    // Only the clock moves: no event, no command, no refresh.
    scene.advance(1);
    let ended = scene
        .gateway
        .expect("the follow's ending", |output| match output {
            GatewayOutput::FollowEnded(end) => Some(*end),
            _ => None,
        })
        .await;

    assert_eq!(ended, FollowEnd::Stop);
    assert_eq!(scene.daemon.handle.stats().reads_cut_at_release, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_a_page_prepared_behind_a_full_window_releases_nothing_after_a_cut() {
    let mut scene = Scene::start(
        router().with_large_page("s-large", workspace(0), 300 * 1024),
        NegativeControls::none(),
    )
    .await;
    scene.connected().await;
    let request = RequestId(7);
    // The screen holds the page: its stream window fills and the rest of
    // the prepared page waits in the daemon.
    scene
        .gateway
        .handle
        .send(GatewayCommand::PausePageReading(request));
    scene
        .gateway
        .handle
        .send(GatewayCommand::RequestPage(crate::v15_scene::newest_page(
            7, "s-large",
        )));
    let daemon = scene.daemon.handle.clone();
    let accepted = move || {
        daemon
            .stats()
            .history_bytes_accepted
            .get(&request)
            .copied()
            .unwrap_or(0)
    };
    scene
        .gateway
        .wait_until("the page filled its stream window", || {
            accepted() + 1024 >= STREAM_WINDOW_BYTES
        })
        .await;

    let person = scene.central.persons[0];
    scene.daemon.update_fences(|fence| {
        fence.person_revisions.insert(person, 2);
    });
    let daemon = scene.daemon.handle.clone();
    scene
        .gateway
        .wait_until("the daemon cut the page at release", || {
            daemon.stats().reads_cut_at_release == 1
        })
        .await;
    // Every daemon turn runs the barrier before it writes, so this is what
    // the transport had taken when the change landed.
    let at_cut = accepted();
    assert!(at_cut < 300 * 1024, "most of the page was still held");
    scene
        .gateway
        .handle
        .send(GatewayCommand::ResumePageReading(request));
    let mut published = false;
    let end = scene
        .gateway
        .expect("the page's ending", |output| match output {
            GatewayOutput::PagePublished { request: id, .. } if *id == request => {
                published = true;
                None
            }
            GatewayOutput::PageEnded { request: id, end } if *id == request => Some(end.clone()),
            _ => None,
        })
        .await;

    assert!(!published, "no old output published");
    assert_eq!(
        end,
        PageEnd::Failed {
            reason: PageFailureReason::BadFrame
        }
    );
    assert_eq!(
        accepted(),
        at_cut,
        "no protected byte accepted after the cut"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_a_follow_event_partway_through_a_frame_releases_nothing_after_a_cut() {
    let mut scene = Scene::start(router(), NegativeControls::none()).await;
    scene.connected().await;
    scene.following().await;
    scene
        .gateway
        .handle
        .send(GatewayCommand::PauseFollowReading);
    let daemon = scene.daemon.handle.clone();
    let live_before = daemon.stats().live_bytes_accepted;
    // An event larger than the stream window: part of it is taken, the
    // rest waits mid-frame in the daemon.
    scene.daemon.live("s-granted", 2, 200 * 1024);
    scene
        .gateway
        .wait_until("part of the event was taken", || {
            daemon.stats().live_bytes_accepted >= live_before + STREAM_WINDOW_BYTES / 2
        })
        .await;

    let kid = scene.central.kid;
    scene.daemon.update_fences(|fence| {
        fence.removed_kids.insert(kid);
    });
    scene
        .gateway
        .wait_until("the daemon cut the follow at release", || {
            daemon.stats().reads_cut_at_release == 1
        })
        .await;
    let at_cut = daemon.stats().live_bytes_accepted;
    assert!(
        at_cut - live_before < 200 * 1024,
        "the rest of the event was still held mid-frame"
    );
    scene
        .gateway
        .handle
        .send(GatewayCommand::ResumeFollowReading);
    let mut shown = false;
    scene
        .gateway
        .expect(
            "the follow stream's reset ends the connection",
            |output| match output {
                GatewayOutput::LiveEvent { .. } => {
                    shown = true;
                    None
                }
                GatewayOutput::ConnectionLost { .. } => Some(()),
                _ => None,
            },
        )
        .await;

    assert!(!shown, "the partly sent event is never shown");
    assert_eq!(
        daemon.stats().live_bytes_accepted,
        at_cut,
        "not even the rest of the frame left"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_the_daemons_own_identity_replacement_closes_its_old_connection() {
    let mut scene = Scene::start(router(), NegativeControls::none()).await;
    let dial = scene.connected().await;
    scene.following().await;

    // The gateway's directory is unchanged: only the daemon knows.
    scene
        .daemon
        .update_fences(|fence| fence.daemon_identity_generation = 2);
    let lost = scene
        .gateway
        .expect("the connection's loss", |output| match output {
            GatewayOutput::ConnectionLost { connection } => Some(*connection),
            GatewayOutput::LiveEvent { .. } => panic!("nothing released after the replacement"),
            _ => None,
        })
        .await;

    assert_eq!(lost, dial.connection);
    assert_eq!(scene.daemon.handle.stats().reads_cut_at_release, 1);
    assert!(
        scene
            .gateway
            .directory
            .check_current(&dial.pin, scene.clock_now())
            .is_ok(),
        "the gateway's own pin was still current: the daemon closed it"
    );
}
