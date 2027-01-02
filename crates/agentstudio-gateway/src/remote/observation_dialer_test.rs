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
use agentstudio_link_quiche::{LinkClock, ManualLinkClock, PeerDirectory};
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
    gateway_link_reconnector::ReconnectTicketSource,
    link_session_addresses::ReplaceableLinkSessions,
    machine_link_tasks::MachineLinkRefusal,
    person_link_settings::{
        CredentialAcquisitionError, CredentialFuture, PersonLinkSettings, PersonLinkUrl,
        PersonUpgradeCredentialProvider, UpgradeAttemptOutcome,
    },
    person_login_watch::watch_person_login_ready,
};

struct LoginRequiredProvider {
    calls: Arc<AtomicUsize>,
    marker: Option<uuid::Uuid>,
}

impl PersonUpgradeCredentialProvider<PersonLinkUrl> for LoginRequiredProvider {
    fn acquire<'a>(
        &'a mut self,
        _: &'a PersonLinkUrl,
        _: UpgradeAttemptOutcome,
    ) -> CredentialFuture<'a> {
        let calls = self.calls.clone();
        let marker = self.marker;
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Err(CredentialAcquisitionError::LoginRequired {
                marker_at_attempt: marker,
            })
        })
    }
}

#[derive(Clone)]
struct ObservationTestTransport {
    clock: ManualLinkClock,
    issued: Arc<AtomicUsize>,
    workspace: String,
}

struct ObservationTestSocket {
    clock: ManualLinkClock,
    issued: Arc<AtomicUsize>,
    workspace: String,
    reply: Option<String>,
}

impl CentralTextSocket for ObservationTestSocket {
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
                    token: format!("obs-ticket-{seq}"),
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

impl CentralWebSocketTransport for ObservationTestTransport {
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
                socket: Box::new(ObservationTestSocket {
                    clock,
                    issued,
                    workspace,
                    reply: None,
                }),
            })
        })
    }
}

impl CorrelationIdIssuer for ObservationTestTransport {
    fn next_correlation_id(&self, ms: u64) -> CorrelationId {
        CorrelationId::mint(uuid::Timestamp::from_unix(uuid::NoContext, ms / 1000, 0))
    }
}

async fn wait_for_pause(login_pause: &LoginPauseCoordinator) {
    for _ in 0..1_024 {
        if login_pause.is_paused() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("shared coordinator did not enter LoginPaused within bounded polls");
}

async fn recv_ticket_bounded(
    presented_rx: &mut mpsc::UnboundedReceiver<WorkspaceTicketBytes>,
    label: &str,
) -> WorkspaceTicketBytes {
    for _ in 0..1_024 {
        if let Ok(ticket) = presented_rx.try_recv() {
            return ticket;
        }
        tokio::task::yield_now().await;
    }
    panic!("{label} did not receive a refreshed ticket within bounded polls");
}

#[tokio::test]
async fn observation_dialer_open_skips_broker_while_paused_and_enters_shared_pause_on_login_required()
 {
    let start_ms = 1_796_691_000_000_u64;
    let clock = ManualLinkClock::at_unix_ms(start_ms);
    let org = fresh_id(1);
    let machine_uuid = fresh_id(2);
    let baseline = fresh_id(3);
    let url = PersonLinkUrl::parse(&format!(
        "wss://central.example/v1/organizations/{org}/ws/cli"
    ))
    .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let transport = Arc::new(ObservationTestTransport {
        clock: clock.clone(),
        issued: Arc::new(AtomicUsize::new(0)),
        workspace: fresh_id(4).to_string(),
    });
    let client = Arc::new(CorePersonLinkClient::new(
        PersonLinkSettings {
            url,
            provider: Box::new(LoginRequiredProvider {
                calls: calls.clone(),
                marker: Some(baseline),
            }),
        },
        Arc::new(clock.clone()),
        transport.clone(),
        transport,
    ));
    let login_pause = Arc::new(LoginPauseCoordinator::new());
    let dialer = ObservationDialer {
        machine: workspace_capability_ticket::MachineId::from_bytes(*machine_uuid.as_bytes())
            .unwrap(),
        tickets: ReconnectTicketSource::Central {
            client,
            scope: TicketScope {
                machine_id: machine_uuid.to_string().parse().unwrap(),
                workspace_ids: None,
            },
        },
        directory: QuichePeerDirectoryAdapter(PeerDirectory::new()),
        clock: Arc::new(clock.clone()),
        addresses: Arc::new(ReplaceableLinkSessions::new(Vec::new())),
        diagnostics: Arc::new(NoopDiagnosticSink),
        login_pause: login_pause.clone(),
    };

    // Part (c): while the shared coordinator is paused, ObservationDialer::open fails fast
    // with ZERO broker calls.
    let _ = login_pause.enter_or_advance_pause(clock.now(), Some(baseline));
    assert!(matches!(
        dialer.open().await,
        Err(MachineLinkRefusal::TicketUnanswered)
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Part (b): once active, LoginRequired during ObservationDialer::open pauses the shared
    // gateway coordinator with the captured baseline, so a second open makes 0 extra calls.
    login_pause.clear_pause_for_connection();
    assert!(dialer.open().await.is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(matches!(
        login_pause.status(),
        LoginPauseStatus::Paused {
            baseline_marker: Some(seen),
            ..
        } if seen == baseline
    ));
    assert!(matches!(
        dialer.open().await,
        Err(MachineLinkRefusal::TicketUnanswered)
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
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

struct BrokerFixture {
    clock: ManualLinkClock,
    org: uuid::Uuid,
    person: uuid::Uuid,
    machine: uuid::Uuid,
    url: PersonLinkUrl,
    login_pause: Arc<LoginPauseCoordinator>,
    mint_calls: Arc<AtomicUsize>,
    client: Arc<CorePersonLinkClient<PersonLinkUrl>>,
    scope: TicketScope,
}

fn build_broker_fixture(
    start_ms: u64,
    mint_sock: std::path::PathBuf,
    marker_path: std::path::PathBuf,
    seed: u64,
) -> BrokerFixture {
    let clock = ManualLinkClock::at_unix_ms(start_ms);
    let org = fresh_id(seed);
    let person = fresh_id(seed + 1);
    let machine = fresh_id(seed + 2);
    let url = PersonLinkUrl::parse(&format!(
        "wss://central.example/v1/organizations/{org}/ws/cli"
    ))
    .unwrap();
    let login_pause = Arc::new(LoginPauseCoordinator::new());
    let mint_calls = Arc::new(AtomicUsize::new(0));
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
    let transport = Arc::new(ObservationTestTransport {
        clock: clock.clone(),
        issued: Arc::new(AtomicUsize::new(0)),
        workspace: fresh_id(seed + 3).to_string(),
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
    let scope = TicketScope {
        machine_id: machine.to_string().parse().unwrap(),
        workspace_ids: None,
    };
    BrokerFixture {
        clock,
        org,
        person,
        machine,
        url,
        login_pause,
        mint_calls,
        client,
        scope,
    }
}

impl BrokerFixture {
    fn spawn_renewal(
        &self,
        connection: u64,
        first_expires_at_ms: u64,
        role: RenewalRole,
    ) -> (
        tokio::task::JoinHandle<()>,
        mpsc::Sender<()>,
        mpsc::UnboundedReceiver<WorkspaceTicketBytes>,
    ) {
        let (ask, asked) = mpsc::channel(1);
        let (tx, rx) = mpsc::unbounded_channel();
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(keep_ticket_fresh(
            self.client.clone(),
            Arc::new(NoopDiagnosticSink),
            Arc::new(self.clock.clone()),
            self.scope.clone(),
            first_expires_at_ms,
            asked,
            RenewalLink {
                initial_connection: ConnectionNumber(connection),
                login_pause: self.login_pause.clone(),
                role,
                events: events_rx,
                present: Box::new(move |ticket| {
                    tx.send(ticket).unwrap();
                    events_tx.send(RenewalEvent::Answer(Ok(()))).unwrap();
                }),
            },
        ));
        (task, ask, rx)
    }
}

#[tokio::test]
async fn observation_renewal_shares_gateway_coordinator_pauses_gateway_and_wakes_within_two_seconds()
 {
    let (_dir, mint_sock, marker_path, listener) = setup_broker_dir();
    let start_ms = 1_796_691_000_000_u64;
    let fx = build_broker_fixture(start_ms, mint_sock, marker_path.clone(), 10);

    let broker_calls = fx.mint_calls.clone();
    let broker_url = fx.url.as_str().to_owned();
    let (org, person, machine) = (fx.org, fx.person, fx.machine);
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
                    bearer: Zeroizing::new(format!("obs.{bearer_seq}.jwt")),
                }
            };
            write_control(&mut stream, &response).await.unwrap();
        }
    });
    // Primary renewal is due at +10 s; observation renewal is due immediately (start_ms).
    let (primary_renewal, _primary_ask, mut primary_rx) =
        fx.spawn_renewal(1, start_ms + 40_000, RenewalRole::Primary);
    let (obs_renewal, _obs_ask, mut obs_rx) =
        fx.spawn_renewal(2, start_ms, RenewalRole::Observation);
    let (clock, login_pause, mint_calls) = (fx.clock, fx.login_pause, fx.mint_calls);

    let watcher = tokio::spawn(watch_person_login_ready(
        marker_path.clone(),
        Arc::new(clock.clone()),
        login_pause.clone(),
    ));

    // Observation hits LoginRequired -> pauses the ONE shared gateway coordinator (1 broker call).
    wait_for_pause(&login_pause).await;
    assert_eq!(mint_calls.load(Ordering::SeqCst), 1);

    // Primary's due timer fires at +30 s while paused -> 0 extra broker calls (pause shared!).
    clock.advance(Duration::from_secs(35));
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    assert_eq!(mint_calls.load(Ordering::SeqCst), 1);
    assert!(login_pause.is_paused());

    // Writing person-login-ready wakes the shared coordinator within literal 2 s ->
    // ONE broker call total (2), and BOTH primary & observation refresh immediately!
    std::fs::write(&marker_path, fresh_id(start_ms + 36_000).to_string()).unwrap();
    clock.advance(Duration::from_secs(2));
    let _primary_ticket = recv_ticket_bounded(&mut primary_rx, "primary renewal").await;
    let _obs_ticket = recv_ticket_bounded(&mut obs_rx, "observation renewal").await;
    assert_eq!(mint_calls.load(Ordering::SeqCst), 2);
    assert_eq!(login_pause.status(), LoginPauseStatus::Active);

    primary_renewal.abort();
    obs_renewal.abort();
    watcher.abort();
    broker_server.abort();
}

async fn wait_for_mint_calls(mint_calls: &AtomicUsize, expected: usize) {
    for _ in 0..1_024 {
        if mint_calls.load(Ordering::SeqCst) >= expected {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!(
        "expected at least {expected} mint.sock calls within bounded polls, got {}",
        mint_calls.load(Ordering::SeqCst),
    );
}

#[tokio::test]
async fn two_shared_renewal_loops_perform_one_fallback_probe_at_sixty_seconds_and_step_to_one_twenty()
 {
    let (_dir, mint_sock, marker_path, listener) = setup_broker_dir();
    let start_ms = 1_796_691_000_000_u64;
    let fx = build_broker_fixture(start_ms, mint_sock, marker_path, 20);
    let broker_calls = fx.mint_calls.clone();
    let broker_server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let _: MintBearerRequest = read_control(&mut stream).await.unwrap();
            broker_calls.fetch_add(1, Ordering::SeqCst);
            let response = MintBearerResponse::Refused {
                reason: MintRefusalReason::LoginRequired,
                retry_after_ms: None,
                detail: "login required".into(),
            };
            write_control(&mut stream, &response).await.unwrap();
        }
    });
    // Loop 1 enters pause first; loop 2 defers to the same +60 s probe instant.
    let (primary, _p_ask, mut primary_rx) = fx.spawn_renewal(1, start_ms, RenewalRole::Primary);
    let (observation, _o_ask, mut obs_rx) =
        fx.spawn_renewal(2, start_ms + 20_000, RenewalRole::Observation);
    let (clock, login_pause, mint_calls) = (fx.clock, fx.login_pause, fx.mint_calls);

    wait_for_pause(&login_pause).await;
    assert_eq!(mint_calls.load(Ordering::SeqCst), 1);
    assert!(matches!(
        login_pause.status(),
        LoginPauseStatus::Paused {
            backoff,
            ..
        } if backoff == Duration::from_secs(60)
    ));

    // Advance through loop 2's original due time up to +59 s: still 1 mint.sock call.
    clock.advance(Duration::from_secs(59));
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
    assert_eq!(mint_calls.load(Ordering::SeqCst), 1);

    // Advance to +60 s: BOTH loops are due simultaneously, yet ONLY ONE mint.sock call fires
    // and backoff advances ONCE from 60 s to 120 s (never skipping to 240 s).
    clock.advance(Duration::from_secs(1));
    wait_for_mint_calls(&mint_calls, 2).await;
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
    assert_eq!(mint_calls.load(Ordering::SeqCst), 2);
    let t60 = clock.now();
    assert!(matches!(
        login_pause.status(),
        LoginPauseStatus::Paused {
            backoff,
            next_probe_at,
            ..
        } if backoff == Duration::from_secs(120) && next_probe_at == t60.after(Duration::from_secs(120))
    ));

    // Advance +119 s: still 2 mint.sock calls; at +120 s: exactly 1 more call (3) -> 240 s.
    clock.advance(Duration::from_secs(119));
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
    assert_eq!(mint_calls.load(Ordering::SeqCst), 2);
    clock.advance(Duration::from_secs(1));
    wait_for_mint_calls(&mint_calls, 3).await;
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
    assert_eq!(mint_calls.load(Ordering::SeqCst), 3);
    assert!(matches!(
        login_pause.status(),
        LoginPauseStatus::Paused {
            backoff,
            ..
        } if backoff == Duration::from_secs(240)
    ));

    assert!(primary_rx.try_recv().is_err());
    assert!(obs_rx.try_recv().is_err());
    primary.abort();
    observation.abort();
    broker_server.abort();
}
