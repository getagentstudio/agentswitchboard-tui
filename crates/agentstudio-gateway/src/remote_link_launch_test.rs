use std::os::unix::fs::PermissionsExt;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use agentstudio_gateway_core::{
    ports::{
        central_transport::{
            CentralSocketError, CentralTextSocket, CentralTransportError, CentralUpgradeResponse,
            CentralWebSocketTransport, DialStageSlot,
        },
        diagnostic_sink::NoopDiagnosticSink,
        id_issuer::CorrelationIdIssuer,
    },
    remote::{
        central_person_link::CentralPersonLinkClient as CorePersonLinkClient,
        login_pause::{LoginPauseCoordinator, LoginPauseStatus},
        person_link_ticket_refresh::{
            RenewalEvent, RenewalLink, RenewalRole, TicketScope, keep_ticket_fresh,
        },
    },
};
use agentstudio_link_quiche::{GatewayHandle, LinkClock, ManualLinkClock, NegativeControls};
use agentstudio_link_wire::{ConnectionNumber, WorkspaceTicketBytes};
use agentstudio_router_broker::{
    broker_wire::{
        MintBearerRequest, MintBearerResponse, MintRefusalReason, read_control, write_control,
    },
    fresh_id,
    peer_transport::{BrokerEndpoint, FixtureUidAuthenticator, PERSON_LOGIN_READY_FILENAME},
};
use central_link_protocol::{
    CentralCall, CentralLinkRpc, CorrelationId, DataFrame, FrameDirection, LinkFrame,
    TypedCallResult, decode_text, encode_text,
    person_link_rpc::{
        IssueMachineCapabilityTicketResult, IssueMachineCapabilityTicketRpc,
        IssuedMachineCapabilityTicket,
    },
};
use fleet_rpc::Envelope;
use futures_util::future::BoxFuture;
use tokio::net::UnixListener;
use tokio::sync::{mpsc, watch};
use zeroize::Zeroizing;

use crate::remote::{
    broker_credential_provider::SignedRouterBrokerProvider,
    machine_link_tasks::OwnedTask,
    person_link_settings::{PersonLinkSettings, PersonLinkUrl},
    person_login_watch::watch_person_login_ready,
    remote_cli_config::{GatewayLinkMode, RouterBrokerGatewayConfig, parse_remote_link_config},
};
use crate::remote_reload_loop::{
    ActivePeer, CentralRefresh, PendingProvider, ReloadRefusal, TicketMode, static_reload_target,
};

#[test]
fn static_peer_refuses_switch_to_router_broker() {
    let id = "01900000-0000-7000-8000-000000000050";
    let config = serde_json::json!({
        "socket": "/private/gateway.sock", "machine_id": id,
        "endpoint": {"service_id": id, "endpoint_id": "codex-local"},
        "router_broker": {"person_id": id},
        "central_person_link": {"url": format!("wss://central.example/v1/organizations/{id}/ws/cli")}
    });
    let next = parse_remote_link_config(&config.to_string()).unwrap();
    let refusal = static_reload_target(next.mode).err().unwrap();
    assert!(matches!(refusal, ReloadRefusal::PeerSource));
    assert_eq!(
        refusal.to_string(),
        "gateway-reload-refused reason=the peer source changed"
    );
}

#[derive(Clone)]
struct LaunchTestTransport {
    clock: ManualLinkClock,
    issued: Arc<AtomicUsize>,
    workspace: String,
}

struct LaunchTestSocket {
    clock: ManualLinkClock,
    issued: Arc<AtomicUsize>,
    workspace: String,
    reply: Option<String>,
}

impl CentralTextSocket for LaunchTestSocket {
    fn send_text(&mut self, text: String) -> BoxFuture<'_, Result<(), CentralSocketError>> {
        let Ok(LinkFrame::Data(DataFrame::CallCentral {
            correlation_id,
            request,
        })) = decode_text(&text, FrameDirection::ToCentral)
        else {
            panic!("expected Central call");
        };
        let CentralCall::IssueMachineCapabilityTicket(envelope) = *request else {
            panic!("expected IssueMachineCapabilityTicket");
        };
        let seq = self.issued.fetch_add(1, Ordering::SeqCst) + 1;
        let reply = IssueMachineCapabilityTicketRpc::reply(Envelope {
            target: envelope.target,
            body: IssueMachineCapabilityTicketResult::Issued {
                ticket: IssuedMachineCapabilityTicket {
                    token: format!("ticket-{seq}"),
                    kid: self.workspace.parse().unwrap(),
                    expires_at_ms: self.clock.now_unix_ms() + 300_000,
                    workspace_ids: vec![self.workspace.parse().unwrap()],
                },
            },
        });
        self.reply = Some(
            encode_text(
                &LinkFrame::Data(DataFrame::CentralCallReply {
                    correlation_id,
                    result: Box::new(TypedCallResult::Answered { reply }),
                }),
                FrameDirection::ToRouter,
            )
            .unwrap(),
        );
        Box::pin(async { Ok(()) })
    }

    fn recv_text(&mut self) -> BoxFuture<'_, Result<String, CentralSocketError>> {
        let reply = self.reply.take();
        Box::pin(async move { reply.ok_or(CentralSocketError::Closed) })
    }
}

impl CentralWebSocketTransport for LaunchTestTransport {
    fn connect<'a>(
        &'a self,
        _: &'a str,
        _: Zeroizing<Vec<u8>>,
        _: &'a DialStageSlot,
    ) -> BoxFuture<'a, Result<CentralUpgradeResponse, CentralTransportError>> {
        let clock = self.clock.clone();
        let issued = self.issued.clone();
        let workspace = self.workspace.clone();
        Box::pin(async move {
            Ok(CentralUpgradeResponse {
                status_code: 101,
                subprotocol_headers: vec![b"switchboard.v1".to_vec()],
                socket: Box::new(LaunchTestSocket {
                    clock,
                    issued,
                    workspace,
                    reply: None,
                }),
            })
        })
    }
}

impl CorrelationIdIssuer for LaunchTestTransport {
    fn next_correlation_id(&self, ms: u64) -> CorrelationId {
        CorrelationId::mint(uuid::Timestamp::from_unix(uuid::NoContext, ms / 1000, 0))
    }
}

fn setup_broker_dir() -> (
    tempfile::TempDir,
    std::path::PathBuf,
    std::path::PathBuf,
    UnixListener,
) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let canonical = dir.path().canonicalize().unwrap();
    let mint_sock = canonical.join("mint.sock");
    let marker_path = canonical.join(PERSON_LOGIN_READY_FILENAME);
    let listener = UnixListener::bind(&mint_sock).unwrap();
    std::fs::set_permissions(&mint_sock, std::fs::Permissions::from_mode(0o600)).unwrap();
    (dir, mint_sock, marker_path, listener)
}

async fn wait_for_pause(login_pause: &LoginPauseCoordinator) {
    for _ in 0..1_024 {
        if login_pause.is_paused() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("gateway renewal did not enter LoginPaused within bounded polls");
}

async fn recv_ticket_bounded(
    presented_rx: &mut mpsc::UnboundedReceiver<WorkspaceTicketBytes>,
) -> WorkspaceTicketBytes {
    for _ in 0..1_024 {
        if let Ok(ticket) = presented_rx.try_recv() {
            return ticket;
        }
        tokio::task::yield_now().await;
    }
    panic!("gateway renewal did not present a refreshed ticket within bounded polls");
}

#[tokio::test]
async fn paused_gateway_wakes_within_two_seconds_of_login_marker_and_resumes_normal_schedule() {
    let (_dir, mint_sock, marker_path, listener) = setup_broker_dir();
    let start_ms = 1_796_691_000_000_u64;
    let clock = ManualLinkClock::at_unix_ms(start_ms);
    let org = fresh_id(1);
    let person = fresh_id(2);
    let machine = fresh_id(3);
    let url = PersonLinkUrl::parse(&format!(
        "wss://central.example/v1/organizations/{org}/ws/cli"
    ))
    .unwrap();
    let login_pause = Arc::new(LoginPauseCoordinator::new());
    let mint_calls = Arc::new(AtomicUsize::new(0));

    let broker_calls = mint_calls.clone();
    let broker_url = url.as_str().to_owned();
    let broker_server = tokio::spawn(async move {
        let mut bearer_seq = 0_u64;
        while let Ok((mut stream, _)) = listener.accept().await {
            let _: MintBearerRequest = read_control(&mut stream).await.unwrap();
            let call = broker_calls.fetch_add(1, Ordering::SeqCst) + 1;
            let response = if call == 1 {
                MintBearerResponse::Refused {
                    reason: MintRefusalReason::LoginRequired,
                    retry_after_ms: None,
                    detail: "login required".into(),
                }
            } else {
                bearer_seq += 1;
                MintBearerResponse::Minted {
                    url: broker_url.clone(),
                    organization_id: org,
                    person_id: person,
                    target_machine_id: machine,
                    bearer: Zeroizing::new(format!("test.{bearer_seq}.jwt")),
                }
            };
            write_control(&mut stream, &response).await.unwrap();
        }
    });

    let provider = SignedRouterBrokerProvider {
        endpoint: BrokerEndpoint {
            path: mint_sock,
            authenticator: Arc::new(FixtureUidAuthenticator),
        },
        person_id: person,
        target_machine_id: machine,
        clock: Arc::new(clock.clone()),
        marker_path: Some(marker_path.clone()),
        login_pause: Some(login_pause.clone()),
    };
    let transport = Arc::new(LaunchTestTransport {
        clock: clock.clone(),
        issued: Arc::new(AtomicUsize::new(0)),
        workspace: fresh_id(4).to_string(),
    });
    let client = Arc::new(CorePersonLinkClient::new(
        PersonLinkSettings {
            url,
            provider: Box::new(provider),
        },
        Arc::new(clock.clone()),
        transport.clone(),
        transport,
    ));

    let (_ask, asked) = mpsc::channel(1);
    let (presented_tx, mut presented_rx) = mpsc::unbounded_channel();
    let (events_tx, events_rx) = mpsc::unbounded_channel();
    let renewal = tokio::spawn(keep_ticket_fresh(
        client,
        Arc::new(NoopDiagnosticSink),
        Arc::new(clock.clone()),
        TicketScope {
            machine_id: machine.to_string().parse().unwrap(),
            workspace_ids: None,
        },
        start_ms,
        asked,
        RenewalLink {
            initial_connection: ConnectionNumber(1),
            login_pause: login_pause.clone(),
            role: RenewalRole::Primary,
            events: events_rx,
            present: Box::new(move |ticket| {
                presented_tx.send(ticket).unwrap();
                events_tx.send(RenewalEvent::Answer(Ok(()))).unwrap();
            }),
        },
    ));
    let watcher = tokio::spawn(watch_person_login_ready(
        marker_path.clone(),
        Arc::new(clock.clone()),
        login_pause.clone(),
    ));

    // Wait for initial LoginRequired -> enters LoginPaused (1 actual mint.sock call).
    wait_for_pause(&login_pause).await;
    assert_eq!(mint_calls.load(Ordering::SeqCst), 1);

    // Advance 10 s without login marker -> still 1 mint.sock call (0 storm).
    clock.advance(Duration::from_secs(10));
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert_eq!(mint_calls.load(Ordering::SeqCst), 1);

    // Write fresh UUIDv7 marker (simulating `codex-router central login`) and advance literal 2 s.
    std::fs::write(&marker_path, fresh_id(start_ms + 12_000).to_string()).unwrap();
    clock.advance(Duration::from_secs(2));
    let ticket = recv_ticket_bounded(&mut presented_rx).await;
    assert_eq!(ticket.as_bytes(), b"ticket-1");
    assert_eq!(mint_calls.load(Ordering::SeqCst), 2);
    assert_eq!(login_pause.status(), LoginPauseStatus::Active);

    renewal.abort();
    watcher.abort();
    broker_server.abort();
}

#[tokio::test]
async fn broker_sighup_emits_one_coalesced_wake_and_single_broker_call() {
    let (_dir, mint_sock, marker_path, listener) = setup_broker_dir();
    let start_ms = 1_796_691_000_000_u64;
    let clock = ManualLinkClock::at_unix_ms(start_ms);
    let org = fresh_id(1);
    let person = fresh_id(2);
    let machine = fresh_id(3);
    let url = PersonLinkUrl::parse(&format!(
        "wss://central.example/v1/organizations/{org}/ws/cli"
    ))
    .unwrap();
    let login_pause = Arc::new(LoginPauseCoordinator::new());
    let mint_calls = Arc::new(AtomicUsize::new(0));

    let broker_calls = mint_calls.clone();
    let broker_url = url.as_str().to_owned();
    let broker_server = tokio::spawn(async move {
        let mut bearer_seq = 0_u64;
        while let Ok((mut stream, _)) = listener.accept().await {
            let _: MintBearerRequest = read_control(&mut stream).await.unwrap();
            let call = broker_calls.fetch_add(1, Ordering::SeqCst) + 1;
            let response = if call == 1 {
                MintBearerResponse::Refused {
                    reason: MintRefusalReason::LoginRequired,
                    retry_after_ms: None,
                    detail: "login required".into(),
                }
            } else {
                bearer_seq += 1;
                MintBearerResponse::Minted {
                    url: broker_url.clone(),
                    organization_id: org,
                    person_id: person,
                    target_machine_id: machine,
                    bearer: Zeroizing::new(format!("test.{bearer_seq}.jwt")),
                }
            };
            write_control(&mut stream, &response).await.unwrap();
        }
    });

    let provider = SignedRouterBrokerProvider {
        endpoint: BrokerEndpoint {
            path: mint_sock,
            authenticator: Arc::new(FixtureUidAuthenticator),
        },
        person_id: person,
        target_machine_id: machine,
        clock: Arc::new(clock.clone()),
        marker_path: Some(marker_path),
        login_pause: Some(login_pause.clone()),
    };
    let transport = Arc::new(LaunchTestTransport {
        clock: clock.clone(),
        issued: Arc::new(AtomicUsize::new(0)),
        workspace: fresh_id(4).to_string(),
    });
    let client = Arc::new(CorePersonLinkClient::new(
        PersonLinkSettings {
            url: url.clone(),
            provider: Box::new(provider),
        },
        Arc::new(clock.clone()),
        transport.clone(),
        transport,
    ));

    let (_ask, asked) = mpsc::channel(1);
    let (presented_tx, mut presented_rx) = mpsc::unbounded_channel();
    let (events_tx, events_rx) = mpsc::unbounded_channel();
    let renewal = tokio::spawn(keep_ticket_fresh(
        client,
        Arc::new(NoopDiagnosticSink),
        Arc::new(clock.clone()),
        TicketScope {
            machine_id: machine.to_string().parse().unwrap(),
            workspace_ids: None,
        },
        start_ms,
        asked,
        RenewalLink {
            initial_connection: ConnectionNumber(1),
            login_pause: login_pause.clone(),
            role: RenewalRole::Primary,
            events: events_rx,
            present: Box::new(move |ticket| {
                presented_tx.send(ticket).unwrap();
                events_tx.send(RenewalEvent::Answer(Ok(()))).unwrap();
            }),
        },
    ));

    // Wait for pause entry (1 actual mint.sock call).
    wait_for_pause(&login_pause).await;
    assert_eq!(mint_calls.load(Ordering::SeqCst), 1);

    // Exercise the real Broker SIGHUP reload path!
    let broker_cfg = RouterBrokerGatewayConfig {
        person_id: person,
        #[cfg(debug_assertions)]
        router_root: None,
    };
    let mut live_peer = ActivePeer::Broker {
        broker: broker_cfg.clone(),
        _feed: OwnedTask(tokio::spawn(std::future::pending())),
        _login_watch: OwnedTask(tokio::spawn(std::future::pending())),
    };
    let (updates, _) = watch::channel::<PendingProvider>(std::sync::Mutex::new(None));
    let refresh = TicketMode::Central(CentralRefresh {
        url: url.clone(),
        workspace_ids: None,
        updates,
        _reloader: OwnedTask(tokio::spawn(std::future::pending())),
        _refreshing: OwnedTask(tokio::spawn(std::future::pending())),
    });
    let (gateway, _outputs) = GatewayHandle::new(Arc::new(clock), NegativeControls::none());
    let next_mode = GatewayLinkMode::RouterBroker {
        broker: broker_cfg,
        url,
        workspace_ids: None,
    };
    refresh
        .reload(next_mode, &mut live_peer, &gateway, &login_pause)
        .unwrap();

    // Exactly ONE coalesced wake -> exactly ONE new mint.sock call (total = 2, never 3).
    let ticket = recv_ticket_bounded(&mut presented_rx).await;
    assert_eq!(ticket.as_bytes(), b"ticket-1");
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert_eq!(mint_calls.load(Ordering::SeqCst), 2);
    assert_eq!(login_pause.status(), LoginPauseStatus::Active);

    renewal.abort();
    broker_server.abort();
}
