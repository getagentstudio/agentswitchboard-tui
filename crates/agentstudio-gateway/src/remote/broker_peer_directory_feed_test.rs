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
    let mut seen = None;
    feed.apply(snapshot(epoch, 8), &mut seen).unwrap();
    assert!(
        feed.apply(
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
    assert!(feed.apply(snapshot(next, 7), &mut seen).is_err());
    assert_eq!(directory.cursor(), None);
    feed.apply(snapshot(next, 8), &mut seen).unwrap();
    assert_eq!(directory.cursor(), Some(1));
}
