use super::*;
use agentstudio_link_quiche::ManualLinkClock;
use agentstudio_router_broker::{
    broker_wire::read_control, fresh_id, peer_transport::FixtureUidAuthenticator,
};
use std::os::unix::fs::PermissionsExt;
use tokio::net::{UnixListener, UnixStream};

/// A provider dialing a real socket whose broker answers only when the test says so.
struct HeldBroker {
    _root: tempfile::TempDir,
    listener: UnixListener,
    clock: ManualLinkClock,
    url: PersonLinkUrl,
    organization: Uuid,
    provider: SignedRouterBrokerProvider,
}

impl HeldBroker {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let private = |path: &std::path::Path, mode| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        private(root.path(), 0o700);
        let path = root.path().canonicalize().unwrap().join("mint.sock");
        let listener = UnixListener::bind(&path).unwrap();
        private(&path, 0o600);
        let clock = ManualLinkClock::at_unix_ms(1_796_691_000_000);
        let organization = fresh_id(1);
        Self {
            _root: root,
            listener,
            url: PersonLinkUrl::parse(&format!(
                "wss://central.example/v1/organizations/{organization}/ws/cli"
            ))
            .unwrap(),
            organization,
            provider: SignedRouterBrokerProvider {
                endpoint: BrokerEndpoint {
                    path,
                    authenticator: Arc::new(FixtureUidAuthenticator),
                },
                person_id: fresh_id(2),
                target_machine_id: fresh_id(3),
                clock: Arc::new(clock.clone()),
            },
            clock,
        }
    }
}

/// The broker has read the whole request and owes the reply.
async fn take_request(listener: &UnixListener) -> UnixStream {
    let (mut peer, _) = listener.accept().await.unwrap();
    let _: MintBearerRequest = read_control(&mut peer).await.unwrap();
    peer
}

#[tokio::test]
async fn a_broker_reply_at_sixteen_seconds_is_accepted() {
    let mut broker = HeldBroker::new();
    let minted = MintBearerResponse::Minted {
        url: broker.url.as_str().to_owned(),
        organization_id: broker.organization,
        person_id: broker.provider.person_id,
        target_machine_id: broker.provider.target_machine_id,
        bearer: Zeroizing::new("test.0.jwt".to_owned()),
    };
    let mut acquired = broker.provider.acquire(&broker.url, Previous::Initial);
    let mut peer = tokio::select! {
        _ = &mut acquired => panic!("settled before the broker replied"),
        peer = take_request(&broker.listener) => peer,
    };
    broker.clock.advance(Duration::from_secs(16));
    assert!(futures_util::poll!(&mut acquired).is_pending());
    write_control(&mut peer, &minted).await.unwrap();
    let credential = acquired.await.unwrap();
    assert!(credential.matches_url(&broker.url));
}

#[tokio::test]
async fn a_hung_broker_is_given_up_at_twenty_seconds() {
    let mut broker = HeldBroker::new();
    let mut acquired = broker.provider.acquire(&broker.url, Previous::Initial);
    let _held = tokio::select! {
        _ = &mut acquired => panic!("settled before the deadline"),
        peer = take_request(&broker.listener) => peer,
    };
    broker.clock.advance(Duration::from_millis(19_999));
    assert!(futures_util::poll!(&mut acquired).is_pending());
    broker.clock.advance(Duration::from_millis(1));
    assert!(matches!(
        futures_util::poll!(&mut acquired),
        std::task::Poll::Ready(Err(Failure::ProviderUnavailable))
    ));
}

#[test]
fn bounds_the_broker_cooldown() {
    for (given, expected) in [(0, 1), (550, 550), (u64::MAX, 300_000)] {
        assert_eq!(
            refusal(Reason::RateLimited, Some(given)),
            Failure::RateLimited {
                retry_after_ms: expected
            }
        );
    }
}
