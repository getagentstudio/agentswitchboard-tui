//! V15 and pq-cryptography R4/R5's release barrier at the hand-over itself:
//! an authority change that commits after a daemon turn's release sweep and
//! before that turn hands a prepared write to the transport still lets no
//! protected byte leave. The change is committed by the transport seam the
//! moment the daemon asks for room with a write waiting
//! (`hand_over_interposer`), and what the transport took after the commit is
//! read at that seam. The gateway never closes the connection itself, so
//! this is the daemon's own enforcement.

use agentstudio_link_quiche::GatewayCommand;
use agentstudio_link_quiche::GatewayOutput;
use agentstudio_link_wire::wire_limits::STREAM_WINDOW_BYTES;
use agentstudio_link_wire::{PageEnd, PageFailureReason, PageRefusalReason, RequestId};

use crate::hand_over_interposer::HandOverInterposer;
use crate::v15_harness::workspace;
use crate::v15_scene::{Scene, newest_page, router};

const LARGE_PAGE_BYTES: usize = 300 * 1024;
const LARGE_EVENT_BYTES: usize = 200 * 1024;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_a_change_committed_between_the_sweep_and_a_page_writes_hand_over_releases_nothing() {
    let interposer = HandOverInterposer::new();
    let mut scene = Scene::start_interposed(
        router().with_large_page("s-large", workspace(0), LARGE_PAGE_BYTES),
        &interposer,
    )
    .await;
    scene.connected().await;
    let request = RequestId(7);
    // The screen holds the page: its window fills and the rest waits,
    // prepared, in the daemon.
    scene
        .gateway
        .handle
        .send(GatewayCommand::PausePageReading(request));
    scene
        .gateway
        .handle
        .send(GatewayCommand::RequestPage(newest_page(7, "s-large")));
    let daemon = scene.daemon.handle.clone();
    scene
        .gateway
        .wait_until("the page filled its stream window", || {
            daemon
                .stats()
                .history_bytes_accepted
                .get(&request)
                .is_some_and(|accepted| accepted + 1024 >= STREAM_WINDOW_BYTES)
        })
        .await;

    // The next hand-over with room commits a person revision first: after
    // the sweep of its turn, before its write.
    let authority = scene.daemon.authority.clone();
    let person = scene.central.persons[0];
    interposer.arm(move || {
        authority.update_fence(|fence| {
            fence.person_revisions.insert(person, 2);
        });
    });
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
            GatewayOutput::ConnectionLost { .. } => panic!("the gateway kept its connection"),
            GatewayOutput::PageEnded { request: id, end } if *id == request => Some(end.clone()),
            _ => None,
        })
        .await;
    // The same connection still answers: the next read is refused at
    // admission under the changed floor.
    let next = scene.gateway.page_end(8, "s-large").await;

    assert!(
        interposer.committed_on().is_some(),
        "the change committed at a hand-over, inside a daemon turn"
    );
    assert_eq!(
        interposer.taken_after_commit().len(),
        0,
        "no protected byte taken after the commit"
    );
    assert!(!published, "no old output published");
    assert_eq!(
        end,
        PageEnd::Failed {
            reason: PageFailureReason::BadFrame
        }
    );
    assert_eq!(
        next,
        PageEnd::Refused {
            reason: PageRefusalReason::NotAdmitted
        }
    );
    assert_eq!(scene.daemon.handle.stats().reads_cut_at_release, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_a_change_committed_between_the_sweep_and_a_follow_writes_hand_over_releases_nothing() {
    let interposer = HandOverInterposer::new();
    let mut scene = Scene::start_interposed(router(), &interposer).await;
    scene.connected().await;
    scene.following().await;
    scene
        .gateway
        .handle
        .send(GatewayCommand::PauseFollowReading);
    let daemon = scene.daemon.handle.clone();
    let live_before = daemon.stats().live_bytes_accepted;
    // An event larger than the stream window: part of it is taken, the rest
    // waits mid-frame, prepared, in the daemon.
    scene.daemon.live("s-granted", 2, LARGE_EVENT_BYTES);
    scene
        .gateway
        .wait_until("part of the event was taken", || {
            daemon.stats().live_bytes_accepted >= live_before + STREAM_WINDOW_BYTES / 2
        })
        .await;

    // The next hand-over with room commits a revoked key first.
    let authority = scene.daemon.authority.clone();
    let kid = scene.central.kid;
    interposer.arm(move || {
        authority.update_fence(|fence| {
            fence.removed_kids.insert(kid);
        });
    });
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

    assert!(
        interposer.committed_on().is_some(),
        "the change committed at a hand-over, inside a daemon turn"
    );
    assert_eq!(
        interposer.taken_after_commit().len(),
        0,
        "not even the rest of the frame was taken after the commit"
    );
    assert!(!shown, "the partly sent event is never shown");
    assert_eq!(daemon.stats().reads_cut_at_release, 1);
}
