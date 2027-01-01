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
        person_link_ticket_refresh::{RenewalEvent, RenewalLink, TicketScope, keep_ticket_fresh},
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

#[tokio::test]
async fn observation_renewal_shares_gateway_coordinator_pauses_gateway_and_wakes_within_two_seconds()
 {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let canonical = dir.path().canonicalize().unwrap();
    let mint_sock = canonical.join("mint.sock");
    let marker_path = canonical.join(PERSON_LOGIN_READY_FILENAME);
    let listener = UnixListener::bind(&mint_sock).unwrap();
    std::fs::set_permissions(&mint_sock, std::fs::Permissions::from_mode(0o600)).unwrap();

    let start_ms = 1_796_691_000_000_u64;
    let clock = ManualLinkClock::at_unix_ms(start_ms);
    let org = fresh_id(10);
    let person = fresh_id(11);
    let machine = fresh_id(12);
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
                    bearer: Zeroizing::new(format!("obs.{bearer_seq}.jwt")),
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
    let transport = Arc::new(ObservationTestTransport {
        clock: clock.clone(),
        issued: Arc::new(AtomicUsize::new(0)),
        workspace: fresh_id(13).to_string(),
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
        machine_id: machine.to_string().parse().unwrap(),
        workspace_ids: None,
    };

    // Primary renewal is due at +10 s; observation renewal is due immediately (start_ms).
    let (_primary_ask, primary_asked) = mpsc::channel(1);
    let (primary_tx, mut primary_rx) = mpsc::unbounded_channel();
    let (primary_events_tx, primary_events_rx) = mpsc::unbounded_channel();
    let primary_renewal = tokio::spawn(keep_ticket_fresh(
        client.clone(),
        Arc::new(NoopDiagnosticSink),
        Arc::new(clock.clone()),
        scope.clone(),
        start_ms + 40_000,
        primary_asked,
        RenewalLink {
            initial_connection: ConnectionNumber(1),
            login_pause: login_pause.clone(),
            reloads: None,
            events: primary_events_rx,
            present: Box::new(move |ticket| {
                primary_tx.send(ticket).unwrap();
                primary_events_tx
                    .send(RenewalEvent::Answer(Ok(())))
                    .unwrap();
            }),
        },
    ));

    let (_obs_ask, obs_asked) = mpsc::channel(1);
    let (obs_tx, mut obs_rx) = mpsc::unbounded_channel();
    let (obs_events_tx, obs_events_rx) = mpsc::unbounded_channel();
    let obs_renewal = tokio::spawn(keep_ticket_fresh(
        client,
        Arc::new(NoopDiagnosticSink),
        Arc::new(clock.clone()),
        scope,
        start_ms,
        obs_asked,
        RenewalLink {
            initial_connection: ConnectionNumber(2),
            login_pause: login_pause.clone(),
            reloads: None,
            events: obs_events_rx,
            present: Box::new(move |ticket| {
                obs_tx.send(ticket).unwrap();
                obs_events_tx.send(RenewalEvent::Answer(Ok(()))).unwrap();
            }),
        },
    ));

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
