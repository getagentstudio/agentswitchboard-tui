use super::*;
use agentstudio_link_quiche::ManualLinkClock;
use agentstudio_router_broker::{
    broker_wire::Algorithm, fresh_id, peer_transport::MacOsPeerAuthenticator,
};
#[test]
fn new_epochs_reset_cursors_but_keep_identity_floors() {
    let machine = fresh_id(1);
    let epoch = fresh_id(2);
    let next = fresh_id(3);
    let directory = PeerDirectory::new();
    let endpoint = BrokerEndpoint {
        path: "unused.sock".into(),
        authenticator: Arc::new(MacOsPeerAuthenticator::for_local_client()),
    };
    let mut feed = BrokerPeerDirectoryFeed::new(
        endpoint,
        machine,
        Arc::new(ManualLinkClock::at_unix_ms(100)),
        directory.clone(),
    );
    let row = BrokerPeerRecord {
        machine_id: machine,
        organization_id: fresh_id(4),
        identity_key_id: fresh_id(5),
        algorithm: Algorithm::MlDsa65,
        serving_generation: 8,
        ml_dsa65_public_key_base64: STANDARD.encode([0; 1952]),
        udp_addr: "127.0.0.1:4040".parse().unwrap(),
        not_after_unix_ms: 200,
    };
    let snapshot = |broker_epoch, serving_generation| Update::Snapshot {
        broker_epoch,
        cursor: 1,
        entries: vec![BrokerPeerRecord {
            serving_generation,
            ..row.clone()
        }],
    };
    let mut apply_update = |update, epoch: &mut Option<Uuid>| {
        let event = decode_update(update, epoch, &feed.floors)?;
        apply(&feed.directory, &mut feed.floors, event)
    };
    let mut seen = None;
    apply_update(snapshot(epoch, 8), &mut seen).unwrap();
    assert!(
        apply_update(
            Update::PeerWithdrawn {
                broker_epoch: next,
                cursor: 2,
                machine_id: machine
            },
            &mut seen
        )
        .is_err()
    );
    directory.reset_subscription();
    let mut seen = None;
    assert!(apply_update(snapshot(next, 7), &mut seen).is_err());
    assert_eq!(directory.cursor(), None);
    assert_eq!(seen, None);
    apply_update(snapshot(next, 8), &mut seen).unwrap();
    assert_eq!(directory.cursor(), Some(1));
}

#[tokio::test]
async fn initial_peer_wait_has_one_deadline_even_when_notified() {
    let clock = ManualLinkClock::at_unix_ms(100);
    let machine = MachineId::from_bytes(*fresh_id(1).as_bytes()).unwrap();
    let directory = PeerDirectory::new();
    let waiting = wait_for_initial_peer(&directory, machine, &clock);
    tokio::pin!(waiting);
    assert!(futures_util::poll!(&mut waiting).is_pending());
    clock.advance(Duration::from_millis(9_999));
    directory.notify();
    assert!(futures_util::poll!(&mut waiting).is_pending());
    clock.advance(Duration::from_millis(1));
    assert_eq!(
        futures_util::poll!(&mut waiting),
        std::task::Poll::Ready(Err(
            "the broker peer directory reported no current daemon peer"
        ))
    );
}

#[tokio::test]
async fn initial_peer_wait_accepts_a_current_snapshot_before_or_after_subscribing() {
    let clock = ManualLinkClock::at_unix_ms(100);
    let id = fresh_id(1);
    let machine = MachineId::from_bytes(*id.as_bytes()).unwrap();
    let directory = PeerDirectory::new();
    let waiting = wait_for_initial_peer(&directory, machine, &clock);
    tokio::pin!(waiting);
    assert!(futures_util::poll!(&mut waiting).is_pending());
    directory
        .apply(Event::Snapshot {
            cursor: 1,
            records: vec![Record {
                machine_id: id,
                organization_id: fresh_id(2),
                identity_key_id: fresh_id(3),
                algorithm: PeerIdentityAlgorithm::MlDsa65,
                generation: 4,
                public_key: vec![7; 1952],
                address: "127.0.0.1:4000".parse().unwrap(),
                not_after_unix_ms: 200,
            }],
        })
        .unwrap();
    assert_eq!(
        futures_util::poll!(&mut waiting),
        std::task::Poll::Ready(Ok(()))
    );
    let existing = wait_for_initial_peer(&directory, machine, &clock);
    tokio::pin!(existing);
    assert_eq!(
        futures_util::poll!(&mut existing),
        std::task::Poll::Ready(Ok(()))
    );
}
