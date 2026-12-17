//! V15 and pq-cryptography V3/R5 on real sockets: the gateway dials only
//! what Central's directory introduces, the far end proves its ML-DSA-65
//! key in TLS 1.3 on the same connection the ticket and the read then use,
//! and the Router reads only for a ticket it verified itself (R40, R2).

use agentstudio_link_core::{DirectoryFeedEvent, FeedApplyRefusal, PeerIdentityNotCurrent};
use agentstudio_link_quiche::{
    GatewayCommand, GatewayOutput, MlDsa65DaemonIdentity, NegativeControls, PeerError, PinVerdict,
    PresentationRefusal, X25519_MLKEM768_GROUP, connect_gateway_introduced, key_digest,
};
use agentstudio_link_wire::wire_limits::{MAX_ENVELOPE_BYTES, MAX_WORKSPACE_TICKET_BYTES};
use agentstudio_link_wire::{PageEnd, PageRefusalReason, RequestId};

use crate::shaped_relay::Relay;
use crate::v15_harness::{RECORD_LIFETIME_MS, workspace};
use crate::v15_scene::{GatewayEnd, IntroducedDaemon, Scene, newest_page, router};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_the_proved_key_the_160_workspace_ticket_and_the_read_share_one_connection() {
    let mut scene = Scene::start(router(), NegativeControls::none()).await;
    let all: Vec<_> = (0..160).map(workspace).collect();
    let ticket = scene.ticket(&all);
    // The largest ticket Central signs travels whole, and could never fit a
    // request's envelope (V3).
    assert!(ticket.len() <= MAX_WORKSPACE_TICKET_BYTES);
    assert!(ticket.len() > MAX_ENVELOPE_BYTES);
    // Asked before the ticket is accepted: held by the gateway, sent after.
    scene
        .gateway
        .handle
        .send(GatewayCommand::RequestPage(newest_page(1, "s-granted")));

    let dial = scene.gateway.dial(&scene.central, ticket).await.unwrap();
    let (proved_on, proof) = scene
        .gateway
        .expect("the far end proved the pinned key", |output| match output {
            GatewayOutput::PeerProved { connection, proof } => Some((*connection, proof.clone())),
            _ => None,
        })
        .await;
    let (accepted_on, grant) = scene
        .gateway
        .expect("the ticket's verdict", |output| match output {
            GatewayOutput::WorkspaceTicketAccepted {
                connection,
                grant_generation,
            } => Some((*connection, *grant_generation)),
            _ => None,
        })
        .await;
    let (read_on, page) = scene
        .gateway
        .expect("the page", |output| match output {
            GatewayOutput::PagePublished {
                request,
                connection,
                page,
            } if *request == RequestId(1) => Some((*connection, page.clone())),
            _ => None,
        })
        .await;

    assert_eq!(dial.pin.address(), scene.daemon.address);
    assert_eq!(proved_on, dial.connection);
    assert_eq!(accepted_on, dial.connection);
    assert_eq!(read_on, dial.connection);
    assert!(proof.tls_1_3);
    assert_eq!(proof.tls_version, "TLSv1.3");
    assert!(proof.established && !proof.in_early_data && !proof.session_reused);
    assert!(
        proof.certificate_verify_ml_dsa_65,
        "CertificateVerify 0x0905"
    );
    assert_eq!(proof.key_exchange_group, Some(X25519_MLKEM768_GROUP));
    assert_eq!(
        proof.leaf_key,
        key_digest(scene.daemon.identity.raw_public_key())
    );
    assert_eq!((proof.pinned_generation, proof.current_generation), (1, 1));
    assert_eq!(grant, 1);
    assert!(matches!(page.end, PageEnd::Whole { .. }));
    let stats = scene.daemon.handle.stats();
    assert_eq!(stats.last_ticket_connection, Some(dial.connection));
    assert_eq!(stats.reads_admitted, 1);
    assert_eq!(stats.streams_refused_by_ticket, 0, "no stream opened early");
    let router = scene.daemon.router.lock().unwrap();
    assert_eq!(
        (
            router.attempted_reads,
            router.ticket_verifications,
            router.admitted_reads
        ),
        (1, 1, 1),
        "the Router verified the ticket itself before reading"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_a_reached_far_end_with_another_key_is_refused_bad_certificate() {
    let scene = Scene::start(router(), NegativeControls::none()).await;
    let elsewhere = tempfile::tempdir().unwrap();
    let pinned = MlDsa65DaemonIdentity::generate(elsewhere.path(), "pinned").unwrap();
    let mut record = scene.daemon.record(&scene.central);
    record.public_key = pinned.raw_public_key().to_vec();
    scene.gateway.publish_snapshot(2, vec![record]);

    let refused = scene
        .gateway
        .dial(&scene.central, scene.ticket(&[workspace(0)]))
        .await;

    let Err(PeerError::HandshakeRefused { verdicts, .. }) = refused else {
        panic!("the handshake must be refused, got {refused:?}");
    };
    // The verify callback saw the real daemon's own key: it was reached.
    assert_eq!(
        verdicts,
        vec![PinVerdict::PinMismatch {
            presented: key_digest(scene.daemon.identity.raw_public_key())
        }]
    );
    let stats = scene.daemon.handle.stats();
    assert_eq!(stats.tickets_accepted + stats.tickets_refused, 0);
    assert_eq!(scene.daemon.attempted_reads(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_a_stale_address_is_refused_and_the_current_one_is_reached() {
    let mut scene = Scene::start(router(), NegativeControls::none()).await;
    // The machine's old address now answers with another daemon's key.
    let stale = IntroducedDaemon::start(
        &scene.central,
        scene.shared_clock(),
        1,
        router(),
        NegativeControls::none(),
    )
    .await;
    let current = scene.daemon.record(&scene.central);
    let mut old = current.clone();
    old.address = stale.address;
    scene.gateway.publish_snapshot(2, vec![old]);

    let refused = scene
        .gateway
        .dial(&scene.central, scene.ticket(&[workspace(0)]))
        .await;
    scene.gateway.publish_snapshot(3, vec![current]);
    let reached = scene.connected().await;
    let end = scene.gateway.page_end(2, "s-granted").await;

    assert!(matches!(
        refused,
        Err(PeerError::HandshakeRefused { ref verdicts, .. })
            if matches!(verdicts.as_slice(), [PinVerdict::PinMismatch { .. }])
    ));
    assert_eq!(stale.attempted_reads(), 0);
    assert_eq!(stale.handle.stats().tickets_refused, 0);
    assert_eq!(reached.pin.address(), scene.daemon.address);
    assert!(matches!(end, PageEnd::Whole { .. }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_a_machine_central_never_introduced_is_not_dialled() {
    let scene = Scene::start(router(), NegativeControls::none()).await;

    // The introduced entry takes a machine, never an address or a key: an
    // address Central did not give cannot be named, and an unknown machine
    // opens no socket.
    let refused = connect_gateway_introduced(
        &scene.gateway.handle,
        &scene.gateway.directory,
        scene.central.other_machine,
        scene.ticket(&[workspace(0)]),
        agentstudio_link_quiche::WindowProfile::Narrow,
    )
    .await;

    assert!(matches!(
        refused,
        Err(PeerError::IdentityNotCurrent(
            PeerIdentityNotCurrent::UnknownMachine { .. }
        ))
    ));
    assert_eq!(scene.gateway.handle.stats().introduced_dials, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_no_snapshot_and_a_record_at_its_not_after_are_not_dialled() {
    let scene = Scene::start(router(), NegativeControls::none()).await;
    let unfed = GatewayEnd::new(scene.shared_clock());

    let not_ready = unfed
        .dial(&scene.central, scene.ticket(&[workspace(0)]))
        .await;
    scene.advance(RECORD_LIFETIME_MS);
    let expired = scene
        .gateway
        .dial(&scene.central, scene.ticket(&[workspace(0)]))
        .await;

    assert!(matches!(
        not_ready,
        Err(PeerError::IdentityNotCurrent(
            PeerIdentityNotCurrent::FeedNotReady
        ))
    ));
    assert!(matches!(
        expired,
        Err(PeerError::IdentityNotCurrent(PeerIdentityNotCurrent::Expired {
            not_after_unix_ms,
            now_unix_ms,
        })) if not_after_unix_ms == now_unix_ms
    ));
    assert_eq!(unfed.handle.stats().introduced_dials, 0, "no socket opened");
    assert_eq!(scene.gateway.handle.stats().introduced_dials, 0);
    assert_eq!(scene.daemon.attempted_reads(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_gaps_malformed_rows_and_stale_generations_hold_the_machine_syncing() {
    let mut scene = Scene::start(router(), NegativeControls::none()).await;
    let record = scene.daemon.record(&scene.central);
    let directory = scene.gateway.directory.clone();
    let delta = |cursor, generation: u64, key_len: usize| {
        let mut row = record.clone();
        row.generation = generation;
        row.public_key.truncate(key_len);
        DirectoryFeedEvent::PeerIdentityChanged {
            cursor,
            record: row,
        }
    };
    let full = record.public_key.len();
    let mut refusals = Vec::new();

    refusals.push(directory.apply(delta(3, 2, full)).unwrap_err());
    refusals.push(directory.apply(delta(2, 2, full)).unwrap_err());
    let latched = scene
        .gateway
        .dial(&scene.central, scene.ticket(&[workspace(0)]))
        .await;
    scene.gateway.publish_snapshot(4, vec![record.clone()]);
    refusals.push(directory.apply(delta(5, 2, full - 1)).unwrap_err());
    let malformed = scene
        .gateway
        .dial(&scene.central, scene.ticket(&[workspace(0)]))
        .await;
    scene.gateway.publish_snapshot(6, vec![record.clone()]);
    refusals.push(directory.apply(delta(7, 1, full)).unwrap_err());
    let not_greater = scene
        .gateway
        .dial(&scene.central, scene.ticket(&[workspace(0)]))
        .await;
    scene.gateway.publish_snapshot(8, vec![record]);
    let recovered = scene.connected().await;

    assert!(matches!(
        refusals[0],
        FeedApplyRefusal::CursorGap {
            expected: 2,
            received: 3
        }
    ));
    assert!(
        matches!(refusals[1], FeedApplyRefusal::MachineSyncing { .. }),
        "the latch"
    );
    assert!(matches!(refusals[2], FeedApplyRefusal::MalformedRecord(_)));
    assert!(matches!(
        refusals[3],
        FeedApplyRefusal::GenerationNotGreater {
            current: 1,
            received: 1
        }
    ));
    for refused in [latched, malformed, not_greater] {
        assert!(matches!(
            refused,
            Err(PeerError::IdentityNotCurrent(
                PeerIdentityNotCurrent::MachineSyncing { .. }
            ))
        ));
    }
    assert_eq!(recovered.pin.generation(), 1);
    assert_eq!(
        scene.gateway.handle.stats().introduced_dials,
        1,
        "only the recovered dial"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_a_replacement_between_pin_selection_and_presentation_sends_nothing() {
    let mut scene = Scene::start(router(), NegativeControls::none()).await;
    let replacement = IntroducedDaemon::start(
        &scene.central,
        scene.shared_clock(),
        2,
        router(),
        NegativeControls::none(),
    )
    .await;
    // The handshake waits behind a blacked-out path while the directory
    // moves on.
    let relay = Relay::start(scene.daemon.address, None).await;
    relay.black_out();
    let mut through_relay = scene.daemon.record(&scene.central);
    through_relay.address = relay.local_addr;
    scene.gateway.publish_snapshot(2, vec![through_relay]);
    let handle = scene.gateway.handle.clone();
    let directory = scene.gateway.directory.clone();
    let machine = scene.central.machine;
    let ticket = scene.ticket(&[workspace(0)]);
    let dial = tokio::spawn(async move {
        connect_gateway_introduced(
            &handle,
            &directory,
            machine,
            ticket,
            agentstudio_link_quiche::WindowProfile::Narrow,
        )
        .await
    });
    let stats_handle = scene.gateway.handle.clone();
    scene
        .gateway
        .wait_until("the pin was selected", || {
            stats_handle.stats().introduced_dials == 1
        })
        .await;

    scene
        .gateway
        .directory
        .apply(DirectoryFeedEvent::PeerIdentityChanged {
            cursor: 3,
            record: replacement.record(&scene.central),
        })
        .unwrap();
    relay.restore();
    let _ = dial.await.unwrap();
    let refusal = scene
        .gateway
        .expect("the presentation gate's verdict", |output| match output {
            GatewayOutput::IntroductionRefused { refusal, .. } => Some(refusal.clone()),
            _ => None,
        })
        .await;

    assert_eq!(
        refusal,
        PresentationRefusal::NotCurrent(PeerIdentityNotCurrent::Superseded {
            pinned_generation: 1,
            current_generation: 2
        })
    );
    let stats = scene.daemon.handle.stats();
    assert_eq!(
        stats.tickets_accepted + stats.tickets_refused,
        0,
        "no ticket presented"
    );
    assert_eq!(scene.daemon.attempted_reads(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_ungranted_unknown_and_local_only_sessions_end_alike_with_no_router_read() {
    let mut scene = Scene::start(
        router()
            .with_session("s-elsewhere", workspace(170))
            .with_local_session("s-local"),
        NegativeControls::none(),
    )
    .await;
    scene
        .gateway
        .dial(&scene.central, scene.ticket(&[workspace(1)]))
        .await
        .unwrap();
    scene.gateway.ticket_accepted().await;

    let mut ends = Vec::new();
    for (request, name) in [
        (1, "s-granted"),
        (2, "s-elsewhere"),
        (3, "s-unknown"),
        (4, "s-local"),
    ] {
        ends.push(scene.gateway.page_end(request, name).await);
    }

    // An existing session in an ungranted workspace, a session that does
    // not exist and one only on this Mac: one ending, no hint, no read.
    let not_admitted = PageEnd::Refused {
        reason: PageRefusalReason::NotAdmitted,
    };
    assert_eq!(ends, vec![not_admitted; 4]);
    assert_eq!(scene.daemon.attempted_reads(), 0);
    assert_eq!(scene.daemon.handle.stats().reads_refused_at_admission, 4);
}

#[tokio::test]
async fn shutdown_drains_a_live_introduced_connection() {
    let mut scene = Scene::start(router(), NegativeControls::none()).await;
    scene.connected().await;
    let address = scene.daemon.address;
    scene.daemon.server.take().unwrap().shutdown().await;
    scene
        .gateway
        .wait_until("gateway saw shutdown", || {
            scene.gateway.handle.current_connection().is_none()
        })
        .await;
    let _bound = tokio::net::UdpSocket::bind(address).await.unwrap();
}
