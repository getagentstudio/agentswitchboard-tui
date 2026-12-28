//! V15 and pq-cryptography R4/R5 on real sockets: a live identity
//! replacement cuts an open follow at release and closes the superseded
//! connection with the identity code, while the next dial from the same
//! gateway and directory reaches the replacement with no restart; and a
//! ticket refresh installs only a grant for the same person, organization
//! and machine, each read keeping the grant it was admitted under.

use agentstudio_link_core::{DirectoryFeedEvent, PeerIdentityNotCurrent};
use agentstudio_link_quiche::{GatewayCommand, GatewayOutput, NegativeControls};
use agentstudio_link_wire::wire_limits::IDENTITY_NOT_CURRENT_CLOSE_CODE;
use agentstudio_link_wire::{FollowEnd, PageEnd, RequestId, TicketRefusalReason};

use crate::v15_harness::{TICKET_TTL_MS, workspace};
use crate::v15_scene::{IntroducedDaemon, Scene, router};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn router_refusal_distinguishes_current_and_superseded_tickets() {
    use crate::v15_scene::{screen, session};
    use agentstudio_link_quiche::DaemonCommand;
    use agentstudio_link_wire::EventNumber;
    enum Order {
        Current,
        RouterFirst,
        DaemonFirst,
        Together,
    }
    for order in [
        Order::Current,
        Order::RouterFirst,
        Order::DaemonFirst,
        Order::Together,
    ] {
        let refresh = !matches!(order, Order::Current);
        let mut scene = Scene::start(router(), NegativeControls::none()).await;
        scene.connected().await;
        scene.following().await;
        scene.advance(100_000);
        if refresh {
            scene
                .gateway
                .handle
                .send(GatewayCommand::RefreshWorkspaceTicket(
                    scene.ticket(&[workspace(0)]),
                ));
            assert_eq!(scene.gateway.ticket_accepted().await, 2);
        }
        if matches!(order, Order::DaemonFirst | Order::Together) {
            scene.advance(TICKET_TTL_MS - 100_000);
        }
        if matches!(order, Order::DaemonFirst) {
            scene
                .gateway
                .wait_until("daemon cut", || {
                    scene.daemon.handle.stats().reads_cut_at_release == 1
                })
                .await;
        }
        scene.daemon.handle.send(DaemonCommand::EndFollow {
            session: session("s-granted"),
            end: FollowEnd::NotAdmitted,
        });
        let end = scene
            .gateway
            .expect("refusal", |out| match out {
                GatewayOutput::FollowEnded(end) => Some(*end),
                _ => None,
            })
            .await;
        assert_eq!(
            end,
            if refresh {
                FollowEnd::Stop
            } else {
                FollowEnd::NotAdmitted
            }
        );
        if refresh {
            scene.gateway.handle.send(GatewayCommand::OpenFollow {
                session: session("s-granted"),
                after: EventNumber(1),
                focus: screen("s-granted"),
            });
            scene
                .gateway
                .wait_until("one replacement", || {
                    scene.daemon.router.lock().unwrap().follow_reads == 2
                })
                .await;
            scene.daemon.live("s-granted", 2, 8);
            scene.daemon.live("s-granted", 3, 8);
            for expected in [2, 3] {
                let next = scene
                    .gateway
                    .expect("next live event", |out| match out {
                        GatewayOutput::LiveEvent { event, .. } => Some(*event),
                        _ => None,
                    })
                    .await;
                assert_eq!(next, EventNumber(expected));
            }
            assert_eq!(scene.daemon.router.lock().unwrap().follow_reads, 2);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_a_live_replacement_cuts_the_follow_at_release_and_the_next_dial_reaches_it() {
    let mut scene = Scene::start(router(), NegativeControls::none()).await;
    let replacement = IntroducedDaemon::start(
        &scene.central,
        scene.shared_clock(),
        2,
        router(),
        NegativeControls::none(),
    )
    .await;
    let first = scene.connected().await;
    scene.following().await;
    // Event 2 waits in the transport, unread, when the replacement lands.
    scene
        .gateway
        .handle
        .send(GatewayCommand::PauseFollowReading);
    let packets_before = scene.gateway.handle.stats().packet_reads;
    scene.daemon.live("s-granted", 2, 8);
    let handle = scene.gateway.handle.clone();
    scene
        .gateway
        .wait_until("event 2 reached the gateway's transport", || {
            handle.stats().packet_reads > packets_before
        })
        .await;

    scene
        .gateway
        .directory
        .apply(DirectoryFeedEvent::PeerIdentityChanged {
            cursor: 2,
            record: replacement.record(&scene.central),
        })
        .unwrap();
    scene
        .gateway
        .handle
        .send(GatewayCommand::ResumeFollowReading);
    let mut shown_after_replacement = Vec::new();
    let reason = scene
        .gateway
        .expect("the cut", |output| match output {
            GatewayOutput::LiveEvent { event, .. } => {
                shown_after_replacement.push(*event);
                None
            }
            GatewayOutput::PeerIdentityNotCurrent { reason, .. } => Some(*reason),
            _ => None,
        })
        .await;
    let daemon = scene.daemon.handle.clone();
    scene
        .gateway
        .wait_until("the superseded daemon saw the identity close code", || {
            daemon.stats().last_peer_close_code == Some(IDENTITY_NOT_CURRENT_CLOSE_CODE)
        })
        .await;
    let next = scene
        .gateway
        .dial(&scene.central, scene.ticket(&[workspace(0)]))
        .await
        .unwrap();
    scene.gateway.ticket_accepted().await;
    let end = scene.gateway.page_end(9, "s-granted").await;

    assert_eq!(
        reason,
        PeerIdentityNotCurrent::Superseded {
            pinned_generation: 1,
            current_generation: 2
        }
    );
    assert!(
        shown_after_replacement.is_empty(),
        "nothing released after the replacement"
    );
    assert_ne!(next.connection, first.connection);
    assert_eq!(next.pin.generation(), 2);
    assert_eq!(next.pin.address(), replacement.address);
    assert_eq!(
        scene.gateway.directory.applied_events(),
        2,
        "no recovery snapshot"
    );
    assert!(matches!(end, PageEnd::Whole { .. }));
    assert_eq!(
        replacement.router.lock().unwrap().page_reads,
        vec![RequestId(9)]
    );
    assert!(scene.daemon.router.lock().unwrap().page_reads.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_a_refresh_for_another_person_or_machine_is_refused_and_changes_no_grant() {
    let mut scene = Scene::start(router(), NegativeControls::none()).await;
    scene.connected().await;
    scene.following().await;

    let mut refusals = Vec::new();
    let other_person = scene.central.ticket(1, &[workspace(0)], scene.clock_now());
    let other_machine = scene.central.ticket_on(
        scene.central.other_machine,
        0,
        &[workspace(0)],
        scene.clock_now(),
    );
    for ticket in [other_person, other_machine] {
        scene
            .gateway
            .handle
            .send(GatewayCommand::RefreshWorkspaceTicket(ticket));
        refusals.push(
            scene
                .gateway
                .expect("the refresh's verdict", |output| match output {
                    GatewayOutput::WorkspaceTicketRefused { reason, .. } => Some(*reason),
                    _ => None,
                })
                .await,
        );
    }
    // The open follow keeps its grant.
    scene.daemon.live("s-granted", 2, 8);
    scene.gateway.live_reached(2).await;
    // A same-identity refresh is the next grant: the refused ones made none.
    scene
        .gateway
        .handle
        .send(GatewayCommand::RefreshWorkspaceTicket(
            scene.ticket(&[workspace(0)]),
        ));
    let refreshed = scene.gateway.ticket_accepted().await;

    // Another person passes the target check and fails the refresh match;
    // another machine fails the target check first. Either way, refused.
    assert_eq!(
        refusals,
        vec![
            TicketRefusalReason::RefreshIdentityMismatch,
            TicketRefusalReason::WrongTarget
        ]
    );
    assert_eq!(refreshed, 2);
    assert_eq!(scene.daemon.handle.stats().reads_cut_at_release, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_a_follow_held_under_grant_a_is_cut_at_as_expiry_while_grant_b_serves_new_reads() {
    let mut scene = Scene::start(router(), NegativeControls::none()).await;
    scene.connected().await;
    // Admitted under grant A, which expires at TICKET_TTL_MS from now.
    scene.following().await;
    scene.advance(100_000);
    scene
        .gateway
        .handle
        .send(GatewayCommand::RefreshWorkspaceTicket(
            scene.ticket(&[workspace(0)]),
        ));
    let grant_b = scene.gateway.ticket_accepted().await;
    let under_b_before = scene.gateway.page_end(3, "s-granted").await;

    scene.advance(TICKET_TTL_MS - 100_000);
    let ended = scene
        .gateway
        .expect("the follow's ending at A's expiry", |output| match output {
            GatewayOutput::FollowEnded(end) => Some(*end),
            _ => None,
        })
        .await;
    let under_b_after = scene.gateway.page_end(4, "s-granted").await;

    assert_eq!(grant_b, 2);
    assert!(matches!(under_b_before, PageEnd::Whole { .. }));
    assert_eq!(ended, FollowEnd::Stop, "A's read kept A's expiry");
    assert!(matches!(under_b_after, PageEnd::Whole { .. }), "B admits");
    assert_eq!(scene.daemon.handle.stats().reads_cut_at_release, 1);
}
