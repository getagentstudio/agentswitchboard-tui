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
        Self::for_central("wss://central.example")
    }

    fn for_central(origin: &str) -> Self {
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
            url: PersonLinkUrl::parse(&format!("{origin}/v1/organizations/{organization}/ws/cli"))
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

    fn minted(&self) -> MintBearerResponse {
        MintBearerResponse::Minted {
            url: self.url.as_str().to_owned(),
            organization_id: self.organization,
            person_id: self.provider.person_id,
            target_machine_id: self.provider.target_machine_id,
            bearer: Zeroizing::new("test.0.jwt".to_owned()),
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
    let minted = broker.minted();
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

/// The whole path a gateway takes to its first ticket, on real sockets and one manual clock.
#[cfg(feature = "staged-authority")]
#[tokio::test]
async fn a_sixteen_second_mint_and_a_one_second_upgrade_end_in_an_issued_ticket() {
    use crate::remote::{
        central_person_link::tests::{MACHINE, answers, bounded},
        person_link_settings::PersonLinkSettings,
    };
    use central_link_protocol::{
        DataFrame, FrameDirection, LinkFrame, TypedCallResult, decode_text, encode_text,
    };
    use futures_util::{SinkExt, StreamExt};
    use hyper::header::{HeaderValue, SEC_WEBSOCKET_PROTOCOL};
    use tokio_tungstenite::tungstenite::{
        Message,
        handshake::server::{Callback, ErrorResponse, Request, Response},
    };
    struct MintedBearerOnly;
    impl Callback for MintedBearerOnly {
        fn on_request(
            self,
            request: &Request,
            mut response: Response,
        ) -> Result<Response, ErrorResponse> {
            if request.headers()[SEC_WEBSOCKET_PROTOCOL] != "switchboard.v1, bearer.test.0.jwt" {
                return Err(ErrorResponse::new(None));
            }
            let named = HeaderValue::from_static("switchboard.v1");
            response.headers_mut().insert(SEC_WEBSOCKET_PROTOCOL, named);
            Ok(response)
        }
    }
    // Arrange
    let central = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let broker = HeldBroker::for_central(&format!("ws://{}", central.local_addr().unwrap()));
    let minted = broker.minted();
    let clock = broker.clock.clone();
    let client = crate::desktop_central_transport::desktop_client(
        PersonLinkSettings {
            url: broker.url,
            provider: Box::new(broker.provider),
        },
        Arc::new(clock.clone()),
    );
    let mut issued =
        Box::pin(client.issue_machine_capability_ticket(MACHINE.parse().unwrap(), None));

    // Act: the broker replies at 16 s, then Central answers the upgrade a second later.
    let mut peer = tokio::select! {
        _ = &mut issued => panic!("settled before the broker replied"),
        peer = take_request(&broker.listener) => peer,
    };
    clock.advance(Duration::from_secs(16));
    assert!(futures_util::poll!(&mut issued).is_pending());
    write_control(&mut peer, &minted).await.unwrap();
    let stream = bounded("the upgrade request", async {
        tokio::select! {
            _ = &mut issued => panic!("settled before the upgrade"),
            stream = async {
                let (stream, _) = central.accept().await.unwrap();
                stream.readable().await.unwrap();
                stream
            } => stream,
        }
    })
    .await;
    clock.advance(Duration::from_secs(1));
    assert!(futures_util::poll!(&mut issued).is_pending());
    let serve = async {
        let mut socket = tokio_tungstenite::accept_hdr_async(stream, MintedBearerOnly)
            .await
            .unwrap();
        let call = socket.next().await.unwrap().unwrap();
        let Ok(LinkFrame::Data(DataFrame::CallCentral {
            correlation_id,
            request,
        })) = decode_text(call.to_text().unwrap(), FrameDirection::ToCentral)
        else {
            panic!("not a call to Central")
        };
        let result: TypedCallResult<_> = answers(1_796_691_300_000, None)(&request);
        let reply = LinkFrame::Data(DataFrame::CentralCallReply {
            correlation_id,
            result: Box::new(result),
        });
        let text = encode_text(&reply, FrameDirection::ToRouter).unwrap();
        socket.send(Message::text(text)).await.unwrap();
        socket
    };
    let (issued, _socket) = bounded("the ticket", async { tokio::join!(issued, serve) }).await;

    // Assert
    let issued = issued.unwrap();
    assert_eq!(issued.ticket.as_bytes(), b"ticket-1");
    assert_eq!(issued.expires_at_ms, 1_796_691_300_000);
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
