use std::os::unix::fs::PermissionsExt;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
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
        link_dialer::{LinkDialError, LinkDialer},
    },
    remote::{
        central_person_link::CentralPersonLinkClient as CorePersonLinkClient,
        gateway_link_reconnector::{
            LinkLifecycleEvent, ReconnectPorts, ReconnectTicketSource, run_link_reconnector,
        },
        login_pause::{LoginPauseCoordinator, LoginPauseStatus},
        person_link_ticket_refresh::{
            RenewalEvent, RenewalLink, RenewalRole, TicketScope, keep_ticket_fresh,
        },
    },
};
use agentstudio_link_quiche::{GatewayCommand, LinkClock, ManualLinkClock, PeerDirectory};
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
use tokio::sync::mpsc;
use zeroize::Zeroizing;

use super::ObservationDialer;
use crate::desktop_link_dialer::QuichePeerDirectoryAdapter;
use crate::remote::{
    broker_credential_provider::SignedRouterBrokerProvider,
    link_session_addresses::ReplaceableLinkSessions,
    machine_link_tasks::MachineLinkRefusal,
    person_link_settings::{PersonLinkSettings, PersonLinkUrl},
};

#[derive(Clone)]
struct CoordTestTransport {
    clock: ManualLinkClock,
    issued: Arc<AtomicUsize>,
    workspace: String,
}

struct CoordTestSocket {
    clock: ManualLinkClock,
    issued: Arc<AtomicUsize>,
    workspace: String,
    reply: Option<String>,
}

impl CentralTextSocket for CoordTestSocket {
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
                    token: format!("coord-ticket-{seq}"),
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

impl CentralWebSocketTransport for CoordTestTransport {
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
                socket: Box::new(CoordTestSocket {
                    clock,
                    issued,
                    workspace,
                    reply: None,
                }),
            })
        })
    }
}

impl CorrelationIdIssuer for CoordTestTransport {
    fn next_correlation_id(&self, ms: u64) -> CorrelationId {
        CorrelationId::mint(uuid::Timestamp::from_unix(uuid::NoContext, ms / 1000, 0))
    }
}

struct CountingLinkDialer {
    dials: Arc<AtomicUsize>,
    next_conn: AtomicUsize,
}

impl LinkDialer for CountingLinkDialer {
    fn dial_introduced(
        &self,
        _: workspace_capability_ticket::MachineId,
        _: WorkspaceTicketBytes,
    ) -> BoxFuture<'_, Result<ConnectionNumber, LinkDialError>> {
        let n = self.next_conn.fetch_add(1, Ordering::SeqCst) as u64;
        self.dials.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move { Ok(ConnectionNumber(n)) })
    }

    fn send_command(&self, _: GatewayCommand) {}
}

struct CoordFixture {
    _dir: tempfile::TempDir,
    clock: ManualLinkClock,
    machine_uuid: uuid::Uuid,
    login_pause: Arc<LoginPauseCoordinator>,
    mint_calls: Arc<AtomicUsize>,
    allow_mint: Arc<AtomicBool>,
    client: Arc<CorePersonLinkClient<PersonLinkUrl>>,
    scope: TicketScope,
    broker_server: tokio::task::JoinHandle<()>,
}

fn setup_coord_fixture(start_ms: u64, seed: u64) -> CoordFixture {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let canonical = dir.path().canonicalize().unwrap();
    let mint_sock = canonical.join("mint.sock");
    let marker_path = canonical.join(PERSON_LOGIN_READY_FILENAME);
    let listener = UnixListener::bind(&mint_sock).unwrap();
    std::fs::set_permissions(&mint_sock, std::fs::Permissions::from_mode(0o600)).unwrap();

    let clock = ManualLinkClock::at_unix_ms(start_ms);
    let org = fresh_id(seed);
    let person = fresh_id(seed + 1);
    let machine_uuid = fresh_id(seed + 2);
    let url = PersonLinkUrl::parse(&format!(
        "wss://central.example/v1/organizations/{org}/ws/cli"
    ))
    .unwrap();
    let login_pause = Arc::new(LoginPauseCoordinator::new());
    let mint_calls = Arc::new(AtomicUsize::new(0));
    let allow_mint = Arc::new(AtomicBool::new(false));

    let broker_calls = mint_calls.clone();
    let broker_allow = allow_mint.clone();
    let broker_url = url.as_str().to_owned();
    let broker_server = tokio::spawn(async move {
        let mut bearer_seq = 0_u64;
        while let Ok((mut stream, _)) = listener.accept().await {
            let _: MintBearerRequest = read_control(&mut stream).await.unwrap();
            broker_calls.fetch_add(1, Ordering::SeqCst);
            let response = if broker_allow.load(Ordering::SeqCst) {
                bearer_seq += 1;
                MintBearerResponse::Minted {
                    url: broker_url.clone(),
                    organization_id: org,
                    person_id: person,
                    target_machine_id: machine_uuid,
                    bearer: Zeroizing::new(format!("coord.{bearer_seq}.jwt")),
                }
            } else {
                MintBearerResponse::Refused {
                    reason: MintRefusalReason::LoginRequired,
                    retry_after_ms: None,
                    detail: "login required".into(),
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
        target_machine_id: machine_uuid,
        clock: Arc::new(clock.clone()),
        marker_path: Some(marker_path),
        login_pause: Some(login_pause.clone()),
    };
    let transport = Arc::new(CoordTestTransport {
        clock: clock.clone(),
        issued: Arc::new(AtomicUsize::new(0)),
        workspace: fresh_id(seed + 3).to_string(),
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
    let scope = TicketScope {
        machine_id: machine_uuid.to_string().parse().unwrap(),
        workspace_ids: None,
    };
    CoordFixture {
        _dir: dir,
        clock,
        machine_uuid,
        login_pause,
        mint_calls,
        allow_mint,
        client,
        scope,
        broker_server,
    }
}

async fn wait_for_pause(login_pause: &LoginPauseCoordinator) {
    for _ in 0..1_024 {
        if login_pause.is_paused() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("coordinator did not enter LoginPaused within bounded polls");
}

async fn wait_for_count(counter: &AtomicUsize, expected: usize, label: &str) {
    for _ in 0..1_024 {
        if counter.load(Ordering::SeqCst) >= expected {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!(
        "{label}: expected at least {expected} within bounded polls, got {}",
        counter.load(Ordering::SeqCst),
    );
}

#[tokio::test]
async fn primary_reconnector_wakes_immediately_with_observation_online_and_connection_one_does_not_collide()
 {
    let start_ms = 1_796_691_000_000_u64;
    let fx = setup_coord_fixture(start_ms, 100);
    let dials = Arc::new(AtomicUsize::new(0));
    let dialer = Arc::new(CountingLinkDialer {
        dials: dials.clone(),
        next_conn: AtomicUsize::new(2),
    });
    let (_obs_ask, obs_asked) = mpsc::channel(1);
    let (obs_tx, mut obs_rx) = mpsc::unbounded_channel();
    let (obs_ev_tx, obs_ev_rx) = mpsc::unbounded_channel();
    let observation = tokio::spawn(keep_ticket_fresh(
        fx.client.clone(),
        Arc::new(NoopDiagnosticSink),
        Arc::new(fx.clock.clone()),
        fx.scope.clone(),
        start_ms + 300_000,
        obs_asked,
        RenewalLink {
            initial_connection: ConnectionNumber(1),
            login_pause: fx.login_pause.clone(),
            role: RenewalRole::Observation,
            events: obs_ev_rx,
            present: Box::new(move |ticket| {
                obs_tx.send(ticket).unwrap();
                obs_ev_tx.send(RenewalEvent::Answer(Ok(()))).unwrap();
            }),
        },
    ));
    let (lifecycle_tx, lifecycle_rx) = mpsc::unbounded_channel();
    let reconnector = tokio::spawn(run_link_reconnector(
        ReconnectPorts {
            gateway: dialer,
            clock: Arc::new(fx.clock.clone()),
            diagnostics: Arc::new(NoopDiagnosticSink),
            login_pause: fx.login_pause.clone(),
        },
        workspace_capability_ticket::MachineId::from_bytes(*fx.machine_uuid.as_bytes()).unwrap(),
        ReconnectTicketSource::Central {
            client: fx.client.clone(),
            scope: fx.scope.clone(),
        },
        ConnectionNumber(1),
        lifecycle_rx,
    ));
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    lifecycle_tx
        .send(LinkLifecycleEvent::ConnectionLost(ConnectionNumber(1)))
        .unwrap();
    wait_for_pause(&fx.login_pause).await;
    assert_eq!(fx.mint_calls.load(Ordering::SeqCst), 1);
    assert_eq!(dials.load(Ordering::SeqCst), 0);
    fx.clock.advance(Duration::from_secs(10));
    fx.allow_mint.store(true, Ordering::SeqCst);
    fx.login_pause.wake_now();
    wait_for_count(&dials, 1, "F1 primary reconnector dial on wake").await;
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        fx.mint_calls.load(Ordering::SeqCst),
        2,
        "F1: 1 new mint.sock call"
    );
    assert!(
        obs_rx.try_recv().is_ok(),
        "F1: observation refreshes via client.recoveries()"
    );
    observation.abort();
    reconnector.abort();
    fx.broker_server.abort();

    let fx4 = setup_coord_fixture(start_ms + 60_000, 120);
    fx4.allow_mint.store(true, Ordering::SeqCst);
    let dials4 = Arc::new(AtomicUsize::new(0));
    let dialer4 = Arc::new(CountingLinkDialer {
        dials: dials4.clone(),
        next_conn: AtomicUsize::new(2),
    });
    let (_obs4_ask, obs4_asked) = mpsc::channel(1);
    let (_obs4_ev_tx, obs4_ev_rx) = mpsc::unbounded_channel();
    let (obs4_tx, _obs4_rx) = mpsc::unbounded_channel();
    let obs4 = tokio::spawn(keep_ticket_fresh(
        fx4.client.clone(),
        Arc::new(NoopDiagnosticSink),
        Arc::new(fx4.clock.clone()),
        fx4.scope.clone(),
        start_ms + 360_000,
        obs4_asked,
        RenewalLink {
            initial_connection: ConnectionNumber(1),
            login_pause: fx4.login_pause.clone(),
            role: RenewalRole::Observation,
            events: obs4_ev_rx,
            present: Box::new(move |ticket| {
                let _ = obs4_tx.send(ticket);
            }),
        },
    ));
    let (lc4_tx, lc4_rx) = mpsc::unbounded_channel();
    let rec4 = tokio::spawn(run_link_reconnector(
        ReconnectPorts {
            gateway: dialer4,
            clock: Arc::new(fx4.clock.clone()),
            diagnostics: Arc::new(NoopDiagnosticSink),
            login_pause: fx4.login_pause.clone(),
        },
        workspace_capability_ticket::MachineId::from_bytes(*fx4.machine_uuid.as_bytes()).unwrap(),
        ReconnectTicketSource::Central {
            client: fx4.client.clone(),
            scope: fx4.scope.clone(),
        },
        ConnectionNumber(1),
        lc4_rx,
    ));
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    // Pause then wake with observation online on ConnectionNumber(1); then lose primary ConnectionNumber(1).
    let _ = fx4
        .login_pause
        .enter_or_advance_pause(fx4.clock.now(), None);
    fx4.login_pause.wake_now();
    // Give observation a tick to attempt claiming wake if it wrongly tried to.
    tokio::task::yield_now().await;
    lc4_tx
        .send(LinkLifecycleEvent::ConnectionLost(ConnectionNumber(1)))
        .unwrap();
    wait_for_count(&dials4, 1, "F4 primary ConnectionLost(1) must dial immediately without colliding with observation ConnectionNumber(1)").await;

    obs4.abort();
    rec4.abort();
    fx4.broker_server.abort();
}

#[tokio::test]
async fn pause_entered_by_observation_dialer_open_probes_once_at_sixty_seconds_and_recovers() {
    let start_ms = 1_796_691_000_000_u64;
    let fx = setup_coord_fixture(start_ms, 200);

    // Primary is online with a 300 s ticket (its own renewal is not due until +270 s).
    let (_p_ask, p_asked) = mpsc::channel(1);
    let (p_tx, mut p_rx) = mpsc::unbounded_channel();
    let (p_ev_tx, p_ev_rx) = mpsc::unbounded_channel();
    let primary = tokio::spawn(keep_ticket_fresh(
        fx.client.clone(),
        Arc::new(NoopDiagnosticSink),
        Arc::new(fx.clock.clone()),
        fx.scope.clone(),
        start_ms + 300_000,
        p_asked,
        RenewalLink {
            initial_connection: ConnectionNumber(1),
            login_pause: fx.login_pause.clone(),
            role: RenewalRole::Primary,
            events: p_ev_rx,
            present: Box::new(move |ticket| {
                p_tx.send(ticket).unwrap();
                p_ev_tx.send(RenewalEvent::Answer(Ok(()))).unwrap();
            }),
        },
    ));
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }

    let dialer = ObservationDialer {
        machine: workspace_capability_ticket::MachineId::from_bytes(*fx.machine_uuid.as_bytes())
            .unwrap(),
        tickets: ReconnectTicketSource::Central {
            client: fx.client.clone(),
            scope: fx.scope.clone(),
        },
        directory: QuichePeerDirectoryAdapter(PeerDirectory::new()),
        clock: Arc::new(fx.clock.clone()),
        addresses: Arc::new(ReplaceableLinkSessions::new(Vec::new())),
        diagnostics: Arc::new(NoopDiagnosticSink),
        login_pause: fx.login_pause.clone(),
    };

    // ObservationDialer::open() fails with LoginRequired at t = 0 -> enters 60 s pause.
    assert!(dialer.open().await.is_err());
    assert_eq!(fx.mint_calls.load(Ordering::SeqCst), 1);
    assert!(fx.login_pause.is_paused());

    // Across +1..+59 s: open() refuses with 0 extra mint calls.
    fx.clock.advance(Duration::from_secs(59));
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    assert!(matches!(
        dialer.open().await,
        Err(MachineLinkRefusal::TicketUnanswered)
    ));
    assert_eq!(fx.mint_calls.load(Ordering::SeqCst), 1);

    // At +60 s (no marker): still LoginRequired -> exactly 1 probe fires and steps to 120 s.
    fx.clock.advance(Duration::from_secs(1));
    wait_for_count(&fx.mint_calls, 2, "F2 fallback probe at +60 s").await;
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
    assert_eq!(fx.mint_calls.load(Ordering::SeqCst), 2);
    assert!(matches!(
        fx.login_pause.status(),
        LoginPauseStatus::Paused { backoff, .. } if backoff == Duration::from_secs(120)
    ));

    // At +180 s (still before primary's +270 s ordinary renewal): login returns without marker
    // -> exactly 1 probe clears pause to Active and refreshes primary.
    fx.allow_mint.store(true, Ordering::SeqCst);
    fx.clock.advance(Duration::from_secs(120));
    wait_for_count(&fx.mint_calls, 3, "F2 fallback probe recovery at +180 s").await;
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
    assert_eq!(fx.mint_calls.load(Ordering::SeqCst), 3);
    assert_eq!(fx.login_pause.status(), LoginPauseStatus::Active);
    assert!(p_rx.try_recv().is_ok());

    primary.abort();
    fx.broker_server.abort();
}

async fn assert_concurrent_active_loops_single_first_refusal(loop_count: usize, seed: u64) {
    let start_ms = 1_796_691_000_000_u64;
    let fx = setup_coord_fixture(start_ms, seed);
    let mut handles = Vec::new();
    let mut asks = Vec::new();
    let mut ev_txs = Vec::new();
    for idx in 0..loop_count {
        let (ask, asked) = mpsc::channel(1);
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        // Due within 0..N ms of each other while Active.
        let handle = tokio::spawn(keep_ticket_fresh(
            fx.client.clone(),
            Arc::new(NoopDiagnosticSink),
            Arc::new(fx.clock.clone()),
            fx.scope.clone(),
            start_ms + idx as u64,
            asked,
            RenewalLink {
                initial_connection: ConnectionNumber(1),
                login_pause: fx.login_pause.clone(),
                role: if idx == 0 {
                    RenewalRole::Primary
                } else {
                    RenewalRole::Observation
                },
                events: ev_rx,
                present: Box::new(|_| panic!("unexpected presentation during LoginRequired")),
            },
        ));
        handles.push(handle);
        asks.push(ask);
        ev_txs.push(ev_tx);
    }

    // Advance 10 ms so all N loops are due together while Active.
    fx.clock.advance(Duration::from_millis(10));
    wait_for_pause(&fx.login_pause).await;
    for _ in 0..128 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        fx.mint_calls.load(Ordering::SeqCst),
        1,
        "F3 ({loop_count} concurrent loops): first refusal must perform exactly 1 mint.sock call",
    );
    assert!(
        matches!(
            fx.login_pause.status(),
            LoginPauseStatus::Paused { backoff, .. } if backoff == Duration::from_secs(60)
        ),
        "F3 ({loop_count} concurrent loops): first pause backoff must stay 60 s, got {:?}",
        fx.login_pause.status(),
    );

    drop(ev_txs);
    drop(asks);
    for handle in handles {
        handle.abort();
    }
    fx.broker_server.abort();
}

#[tokio::test]
async fn concurrent_active_loops_make_one_mint_call_and_enter_sixty_second_pause() {
    assert_concurrent_active_loops_single_first_refusal(2, 300).await;
    assert_concurrent_active_loops_single_first_refusal(4, 310).await;
}
