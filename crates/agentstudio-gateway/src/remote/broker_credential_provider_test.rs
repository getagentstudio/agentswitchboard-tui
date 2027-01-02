use super::*;
use agentstudio_link_quiche::ManualLinkClock;
use agentstudio_router_broker::{
    broker_wire::read_control,
    fresh_id,
    peer_transport::{FixtureUidAuthenticator, PERSON_LOGIN_READY_FILENAME},
};
use std::os::unix::fs::PermissionsExt;
use tokio::net::{UnixListener, UnixStream};

/// A provider dialing a real socket whose broker answers only when the test says so.
struct HeldBroker {
    _root: tempfile::TempDir,
    marker_path: PathBuf,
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
        let canonical = root.path().canonicalize().unwrap();
        let path = canonical.join("mint.sock");
        let marker_path = canonical.join(PERSON_LOGIN_READY_FILENAME);
        let listener = UnixListener::bind(&path).unwrap();
        private(&path, 0o600);
        let clock = ManualLinkClock::at_unix_ms(1_796_691_000_000);
        let organization = fresh_id(1);
        Self {
            _root: root,
            marker_path: marker_path.clone(),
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
                marker_path: Some(marker_path),
                login_pause: None,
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
            refusal(Reason::RateLimited, Some(given), None),
            Failure::RateLimited {
                retry_after_ms: expected
            }
        );
    }
}

#[tokio::test]
async fn login_required_captures_pre_attempt_marker_baseline_inside_acquire() {
    let mut broker = HeldBroker::new();
    let u1 = fresh_id(1_796_691_000_000);
    let u2 = fresh_id(1_796_691_005_000);
    std::fs::write(&broker.marker_path, u1.to_string()).unwrap();

    // Start acquire: samples u1 right before dialing mint.sock.
    let mut acquired = broker.provider.acquire(&broker.url, Previous::Initial);
    let mut peer = tokio::select! {
        _ = &mut acquired => panic!("settled before broker replied"),
        peer = take_request(&broker.listener) => peer,
    };

    // Write u2 while mint.sock is still in flight; refusal MUST still carry u1 so the
    // pause watcher immediately detects u2 != u1 on pause entry.
    std::fs::write(&broker.marker_path, u2.to_string()).unwrap();
    write_control(
        &mut peer,
        &MintBearerResponse::Refused {
            reason: Reason::LoginRequired,
            retry_after_ms: None,
            detail: "login required".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        acquired.await.err(),
        Some(Failure::LoginRequired {
            marker_at_attempt: Some(u1)
        })
    );

    // Next attempt sees u2 when sampled right before mint.sock.
    let mut acquired_second = broker.provider.acquire(&broker.url, Previous::Initial);
    let mut peer_second = tokio::select! {
        _ = &mut acquired_second => panic!("settled before broker replied"),
        peer = take_request(&broker.listener) => peer,
    };
    write_control(
        &mut peer_second,
        &MintBearerResponse::Refused {
            reason: Reason::LoginRequired,
            retry_after_ms: None,
            detail: "login required".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        acquired_second.await.err(),
        Some(Failure::LoginRequired {
            marker_at_attempt: Some(u2)
        })
    );
}

#[tokio::test]
async fn marker_written_during_dial_lock_wait_is_sampled_inside_acquire_without_false_wake() {
    use crate::remote::{
        central_person_link::PersonLinkError, person_link_settings::PersonLinkSettings,
    };

    let broker = HeldBroker::new();
    let u1 = fresh_id(1_796_691_000_000);
    let u1b = fresh_id(1_796_691_002_000);
    std::fs::write(&broker.marker_path, u1.to_string()).unwrap();

    let clock = broker.clock.clone();
    let client = Arc::new(crate::desktop_central_transport::desktop_client(
        PersonLinkSettings {
            url: broker.url,
            provider: Box::new(broker.provider),
        },
        Arc::new(clock),
    ));

    // Call 1 acquires CentralPersonLinkClient's `dial` mutex and reaches mint.sock.
    let mut call_one = Box::pin(client.list_person_sessions(None));
    let mut peer_one = tokio::select! {
        _ = &mut call_one => panic!("call 1 settled before broker replied"),
        peer = take_request(&broker.listener) => peer,
    };

    // Call 2 is queued waiting on `self.dial.lock()` — it has NOT entered acquire yet.
    let mut call_two = Box::pin(client.list_person_sessions(None));
    assert!(futures_util::poll!(&mut call_two).is_pending());

    // Write u1b while call 2 is blocked on `dial.lock()`.
    std::fs::write(&broker.marker_path, u1b.to_string()).unwrap();

    // Refuse call 1 -> carries u1, releases `dial.lock()`.
    write_control(
        &mut peer_one,
        &MintBearerResponse::Refused {
            reason: Reason::LoginRequired,
            retry_after_ms: None,
            detail: "login required".into(),
        },
    )
    .await
    .unwrap();
    let err_one = call_one.await.unwrap_err();
    assert_eq!(
        err_one,
        PersonLinkError::Credential(Failure::LoginRequired {
            marker_at_attempt: Some(u1)
        })
    );

    // Call 2 now enters `SignedRouterBrokerProvider::acquire`, sampling u1b right before mint.sock.
    let mut peer_two = tokio::select! {
        _ = &mut call_two => panic!("call 2 settled before broker replied"),
        peer = take_request(&broker.listener) => peer,
    };
    write_control(
        &mut peer_two,
        &MintBearerResponse::Refused {
            reason: Reason::LoginRequired,
            retry_after_ms: None,
            detail: "login required".into(),
        },
    )
    .await
    .unwrap();
    let err_two = call_two.await.unwrap_err();
    assert_eq!(
        err_two,
        PersonLinkError::Credential(Failure::LoginRequired {
            marker_at_attempt: Some(u1b)
        })
    );
}

#[tokio::test]
async fn stale_paused_probe_queued_on_dial_lock_does_not_repause_after_wake() {
    use agentstudio_gateway_core::{
        ports::diagnostic_sink::NoopDiagnosticSink,
        remote::{
            login_pause::{LoginPauseCoordinator, LoginPauseStatus},
            person_link_ticket_refresh::{
                RenewalLink, RenewalRole, TicketScope, keep_ticket_fresh,
            },
        },
    };
    use agentstudio_link_wire::ConnectionNumber;
    use tokio::sync::mpsc;

    let mut broker = HeldBroker::new();
    let login_pause = Arc::new(LoginPauseCoordinator::new());
    broker.provider.login_pause = Some(login_pause.clone());
    let clock = broker.clock.clone();
    let machine_id: workspace_ids::MachineId = broker
        .provider
        .target_machine_id
        .to_string()
        .parse()
        .unwrap();
    let client = Arc::new(crate::desktop_central_transport::desktop_client(
        crate::remote::person_link_settings::PersonLinkSettings {
            url: broker.url,
            provider: Box::new(broker.provider),
        },
        Arc::new(clock.clone()),
    ));

    // Hold `CentralPersonLinkClient::dial.lock()` with an ordinary call while Active.
    let mut held_call = Box::pin(client.list_person_sessions(None));
    let mut held_peer = tokio::select! {
        _ = &mut held_call => panic!("held call settled before broker replied"),
        peer = take_request(&broker.listener) => peer,
    };

    // Enter Paused(gen=1, next_probe_at = t0 + 60 s) and clear its initial diagnostic flag.
    let _ = login_pause.enter_or_advance_pause(clock.now(), None);
    assert!(login_pause.take_entered_diagnostic());

    // Spawn an observation renewal whose ticket is due at t0 + 60 s so it claims
    // PausedProbe(1) and queues behind `held_call` on `dial.lock()`.
    let (_ask, asked) = mpsc::channel(1);
    let (_ev_tx, ev_rx) = mpsc::unbounded_channel();
    let renewal = tokio::spawn(keep_ticket_fresh(
        client.clone(),
        Arc::new(NoopDiagnosticSink),
        Arc::new(clock.clone()),
        TicketScope {
            machine_id,
            workspace_ids: None,
        },
        clock.now_unix_ms() + 60_000,
        asked,
        RenewalLink {
            initial_connection: ConnectionNumber(1),
            login_pause: login_pause.clone(),
            role: RenewalRole::Observation,
            events: ev_rx,
            present: Box::new(|_| {}),
        },
    ));

    clock.advance(Duration::from_secs(60));
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }

    // While PausedProbe(1) is queued on `dial.lock()`, a SIGHUP wake clears pause -> Active
    // and arms `WakeDispatchState::Pending` (no marker file present).
    login_pause.wake_now();
    assert_eq!(login_pause.status(), LoginPauseStatus::Active);

    // Finish `held_call` with a non-login refusal so `dial.lock()` is released to the
    // queued PausedProbe(1).
    write_control(
        &mut held_peer,
        &MintBearerResponse::Refused {
            reason: Reason::ProviderUnavailable,
            retry_after_ms: None,
            detail: "transient".into(),
        },
    )
    .await
    .unwrap();
    let _ = held_call.await;
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }

    // F8: the superseded PausedProbe(1) must NOT re-pause the healthy Active coordinator,
    // must NOT emit a false entered diagnostic, and must NOT discard the Pending wake.
    assert_eq!(
        login_pause.status(),
        LoginPauseStatus::Active,
        "F8: superseded PausedProbe must not re-pause an Active login",
    );
    assert!(
        !login_pause.take_entered_diagnostic(),
        "F8: superseded PausedProbe must not emit a false entered diagnostic",
    );
    assert!(
        login_pause
            .try_claim_renewal_wake(ConnectionNumber(1))
            .is_some(),
        "F8: Pending wake must remain intact after superseded PausedProbe short-circuits",
    );

    renewal.abort();
}
