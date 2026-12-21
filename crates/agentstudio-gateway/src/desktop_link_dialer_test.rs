use super::*;
use agentstudio_link_core::{
    AuthorityFenceState, GatewayOutput, PeerIdentityAlgorithm, PeerIdentityRecord,
    PresentationRefusal,
};
use agentstudio_link_quiche::{
    DaemonAuthority, DaemonHandle, ManualLinkClock, MlDsa65DaemonIdentity, NegativeControls,
    scripted_peer::PeerSource, start_daemon,
};
use std::sync::{Arc, Mutex};
use workspace_capability_ticket::{
    KeyAlgorithm, KeyPurpose, KeyState, KeyValidationStatus, OrganizationId, TicketKeyEntry,
    TicketKeyId, ValidatedTicketKeySet,
};

#[tokio::test]
async fn a_generation_bump_after_pin_selection_refuses_the_real_presentation_gate() {
    let id = agentstudio_router_broker::fresh_id;
    let clock = Arc::new(ManualLinkClock::at_unix_ms(100));
    let identity = MlDsa65DaemonIdentity::generate_ephemeral().unwrap();
    let machine = MachineId::from_bytes(*id(1).as_bytes()).unwrap();
    let organization = OrganizationId::from_bytes(*id(2).as_bytes()).unwrap();
    let issuer = MlDsa65DaemonIdentity::generate_ephemeral().unwrap();
    let keys = ValidatedTicketKeySet::try_new(
        1,
        [TicketKeyEntry {
            kid: TicketKeyId::from_bytes(*id(3).as_bytes()).unwrap(),
            algorithm: KeyAlgorithm::MlDsa65,
            purpose: KeyPurpose::WorkspaceCapabilityTicket,
            state: KeyState::Active,
            public_key: issuer.raw_public_key().to_vec(),
            validation: KeyValidationStatus::ValidatedByUnwrapAndDerive,
        }],
    )
    .unwrap();
    let authority = DaemonAuthority::new(
        clock.clone(),
        machine,
        organization,
        keys,
        AuthorityFenceState {
            daemon_identity_generation: 1,
            ..AuthorityFenceState::default()
        },
    );
    let daemon = DaemonHandle::new_with_authority(
        Arc::new(Mutex::new(PeerSource::default())),
        NegativeControls::none(),
        authority,
        1,
    );
    let server = start_daemon(
        "127.0.0.1:0".parse().unwrap(),
        WindowProfile::Narrow,
        daemon,
        &identity,
        clock.clone(),
    )
    .await
    .unwrap();
    let mut record = PeerIdentityRecord {
        algorithm: PeerIdentityAlgorithm::MlDsa65,
        public_key: identity.raw_public_key().to_vec(),
        generation: 1,
        identity_key_id: id(4),
        machine_id: uuid::Uuid::from_bytes(*machine.as_bytes()),
        organization_id: uuid::Uuid::from_bytes(*organization.as_bytes()),
        address: server.local_addr,
        not_after_unix_ms: 10_000,
    };
    let directory = QuichePeerDirectoryAdapter(PeerDirectory::new());
    let feed: &dyn PeerDirectoryPort = &directory;
    feed.apply(DirectoryFeedEvent::Snapshot {
        cursor: 1,
        records: vec![record.clone()],
    })
    .unwrap();
    let (gateway, mut outputs) = GatewayHandle::new(clock, NegativeControls::none());
    let dialer = QuicheLinkDialer {
        gateway,
        directory: directory.clone(),
    };
    let mut dial = dialer.dial_introduced(
        machine,
        WorkspaceTicketBytes::new(b"test".to_vec()).unwrap(),
    );
    // On the current-thread executor the server cannot process the handshake until we yield.
    assert!(futures_util::poll!(&mut dial).is_pending());
    record.generation = 2;
    feed.apply(DirectoryFeedEvent::PeerIdentityChanged { cursor: 2, record })
        .unwrap();
    let _dial_result = dial.await;
    let output = outputs.recv().await.unwrap();
    assert!(
        matches!(
            output,
            GatewayOutput::IntroductionRefused {
                refusal: PresentationRefusal::NotCurrent(PeerIdentityNotCurrent::Superseded {
                    pinned_generation: 1,
                    current_generation: 2
                }),
                ..
            }
        ),
        "{output:?}"
    );
    server.shutdown().await;
}
