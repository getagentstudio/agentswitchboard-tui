//! C10(1) & C10(8): In-process real `CentralPersonLinkClient` + counting broker
//! provider proving `LoginPaused` suppresses 5 s storms and denied-read pulses
//! across online renewal and reconnect, and probes at `60 -> 120 -> 240 -> 300 s`.

use std::sync::{
    Arc, Mutex as StdMutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use agentstudio_gateway_core::{
    ports::{
        central_transport::{
            CentralSocketError, CentralTextSocket, CentralTransportError, CentralUpgradeResponse,
            CentralWebSocketTransport, DialStageSlot,
        },
        diagnostic_sink::{DiagnosticSink, GatewayDiagnostic},
        id_issuer::CorrelationIdIssuer,
        link_dialer::{LinkDialError, LinkDialer},
    },
    remote::{
        central_person_link::CentralPersonLinkClient as CorePersonLinkClient,
        gateway_link_reconnector::{
            LinkLifecycleEvent, ReconnectPorts, ReconnectTicketSource, run_link_reconnector,
        },
        login_pause::{BrokerDialPermit, LoginPauseCoordinator, LoginPauseStatus},
        person_link_settings::{
            CredentialAcquisitionError, CredentialFuture, PersonBearerToken,
            PersonLinkSettings as CorePersonLinkSettings, PersonLinkUrl as CorePersonLinkUrl,
            PersonUpgradeCredential as CoreUpgradeCredential, PersonUpgradeCredentialProvider,
            UpgradeAttemptOutcome,
        },
        person_link_ticket_refresh::{
            RenewalEvent, RenewalLink, RenewalRole, TicketScope, keep_ticket_fresh,
        },
    },
};
use agentstudio_link_core::GatewayCommand;
use agentstudio_link_quiche::{LinkClock, ManualLinkClock};
use agentstudio_link_wire::{ConnectionNumber, WorkspaceTicketBytes};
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
use tokio::sync::mpsc;
use workspace_capability_ticket::MachineId;
use zeroize::Zeroizing;

const START_MS: u64 = 1_796_691_000_000;
const TEST_ORG: &str = "01938a3e-7c2d-7a11-8b22-334455667731";
const TEST_MACHINE: &str = "01938a3e-7c2d-7a11-8b22-334455667741";
const TEST_WORKSPACE: &str = "01938a3e-7c2d-7a11-8b22-334455667755";

#[derive(Clone, Copy)]
enum ProviderMode {
    LoginRequired,
    Issue,
}

struct CountingBroker {
    mode: Arc<StdMutex<ProviderMode>>,
    acquires: Arc<AtomicUsize>,
    token_seq: u64,
    login_pause: Arc<LoginPauseCoordinator>,
}

impl PersonUpgradeCredentialProvider<CorePersonLinkUrl> for CountingBroker {
    fn acquire<'a>(
        &'a mut self,
        url: &'a CorePersonLinkUrl,
        previous: UpgradeAttemptOutcome,
    ) -> CredentialFuture<'a, CorePersonLinkUrl> {
        self.acquire_with_permit(url, previous, BrokerDialPermit::Ordinary)
    }

    fn acquire_with_permit<'a>(
        &'a mut self,
        url: &'a CorePersonLinkUrl,
        _: UpgradeAttemptOutcome,
        permit: BrokerDialPermit,
    ) -> CredentialFuture<'a, CorePersonLinkUrl> {
        let mode = *self.mode.lock().unwrap();
        self.acquires.fetch_add(1, Ordering::SeqCst);
        if let BrokerDialPermit::Wake(id) = permit {
            self.login_pause.mark_renewal_wake_dispatched(id);
        }
        self.token_seq += 1;
        let token = format!("jwt.{}", self.token_seq);
        let url = url.clone();
        Box::pin(async move {
            match mode {
                ProviderMode::LoginRequired => Err(CredentialAcquisitionError::LoginRequired {
                    marker_at_attempt: None,
                }),
                ProviderMode::Issue => Ok(CoreUpgradeCredential::new(
                    url,
                    PersonBearerToken::parse(&token).unwrap(),
                )),
            }
        })
    }
}

#[derive(Clone)]
struct InstantCentralTransport {
    clock: ManualLinkClock,
    issued: Arc<AtomicUsize>,
}

struct InstantTicketSocket {
    clock: ManualLinkClock,
    issued: Arc<AtomicUsize>,
    reply: Option<String>,
}

impl CentralTextSocket for InstantTicketSocket {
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
                    kid: TEST_WORKSPACE.parse().unwrap(),
                    expires_at_ms: self.clock.now_unix_ms() + 300_000,
                    workspace_ids: vec![TEST_WORKSPACE.parse().unwrap()],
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

impl CentralWebSocketTransport for InstantCentralTransport {
    fn connect<'a>(
        &'a self,
        _: &'a str,
        _: Zeroizing<Vec<u8>>,
        _: &'a DialStageSlot,
    ) -> BoxFuture<'a, Result<CentralUpgradeResponse, CentralTransportError>> {
        let (clock, issued) = (self.clock.clone(), self.issued.clone());
        Box::pin(async move {
            Ok(CentralUpgradeResponse {
                status_code: 101,
                subprotocol_headers: vec![b"switchboard.v1".to_vec()],
                socket: Box::new(InstantTicketSocket {
                    clock,
                    issued,
                    reply: None,
                }),
            })
        })
    }
}

impl CorrelationIdIssuer for InstantCentralTransport {
    fn next_correlation_id(&self, ms: u64) -> CorrelationId {
        CorrelationId::mint(uuid::Timestamp::from_unix(uuid::NoContext, ms / 1000, 0))
    }
}

struct RecordingDiagnostics(Arc<StdMutex<Vec<String>>>);
impl DiagnosticSink for RecordingDiagnostics {
    fn emit(&self, event: GatewayDiagnostic) {
        self.0.lock().unwrap().push(format!("{event:?}"));
    }
}

fn counting_client(
    clock: &ManualLinkClock,
    mode: Arc<StdMutex<ProviderMode>>,
    acquires: Arc<AtomicUsize>,
    login_pause: Arc<LoginPauseCoordinator>,
) -> Arc<CorePersonLinkClient<CorePersonLinkUrl>> {
    let url = CorePersonLinkUrl::parse(&format!(
        "wss://central.example/v1/organizations/{TEST_ORG}/ws/cli"
    ))
    .unwrap();
    let transport = Arc::new(InstantCentralTransport {
        clock: clock.clone(),
        issued: Arc::new(AtomicUsize::new(0)),
    });
    Arc::new(CorePersonLinkClient::new(
        CorePersonLinkSettings {
            url,
            provider: Box::new(CountingBroker {
                mode,
                acquires,
                token_seq: 0,
                login_pause,
            }),
        },
        Arc::new(clock.clone()),
        transport.clone(),
        transport,
    ))
}

#[tokio::test]
async fn online_login_required_pauses_ignores_denied_read_pulses_and_emits_one_diagnostic() {
    let clock = ManualLinkClock::at_unix_ms(START_MS);
    let mode = Arc::new(StdMutex::new(ProviderMode::LoginRequired));
    let acquires = Arc::new(AtomicUsize::new(0));
    let login_pause = Arc::new(LoginPauseCoordinator::new());
    let diags = Arc::new(StdMutex::new(Vec::new()));
    let client = counting_client(&clock, mode.clone(), acquires.clone(), login_pause.clone());

    let (ask, asked) = mpsc::channel(4);
    let (presented_tx, mut presented_rx) = mpsc::unbounded_channel();
    let (events_tx, events_rx) = mpsc::unbounded_channel();
    let mut worker = Box::pin(keep_ticket_fresh(
        client,
        Arc::new(RecordingDiagnostics(diags.clone())),
        Arc::new(clock.clone()),
        TicketScope {
            machine_id: TEST_MACHINE.parse().unwrap(),
            workspace_ids: None,
        },
        START_MS + 300_000,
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

    assert!(futures_util::poll!(&mut worker).is_pending());
    clock.advance(Duration::from_secs(270));
    assert!(futures_util::poll!(&mut worker).is_pending());
    assert_eq!(acquires.load(Ordering::SeqCst), 1);
    assert!(login_pause.is_paused());
    assert_eq!(diags.lock().unwrap().len(), 1);

    for _ in 0..5 {
        ask.try_send(()).unwrap();
        clock.advance(Duration::from_secs(11));
        assert!(futures_util::poll!(&mut worker).is_pending());
    }
    assert_eq!(acquires.load(Ordering::SeqCst), 1);
    assert_eq!(diags.lock().unwrap().len(), 1);

    *mode.lock().unwrap() = ProviderMode::Issue;
    login_pause.wake_now();
    assert!(futures_util::poll!(&mut worker).is_pending());
    assert_eq!(acquires.load(Ordering::SeqCst), 2);
    assert_eq!(login_pause.status(), LoginPauseStatus::Active);
    assert_eq!(presented_rx.try_recv().unwrap().as_bytes(), b"ticket-1");
}

struct CountingDialer(Arc<AtomicUsize>);
impl LinkDialer for CountingDialer {
    fn dial_introduced(
        &self,
        _: MachineId,
        _: WorkspaceTicketBytes,
    ) -> BoxFuture<'_, Result<ConnectionNumber, LinkDialError>> {
        let next = self.0.fetch_add(1, Ordering::SeqCst) + 2;
        Box::pin(async move { Ok(ConnectionNumber(u64::try_from(next).unwrap())) })
    }
    fn send_command(&self, _: GatewayCommand) {}
}

#[tokio::test]
async fn disconnected_reconnector_login_required_pauses_over_fifty_five_seconds_with_zero_extra_broker_calls()
 {
    let clock = ManualLinkClock::at_unix_ms(START_MS);
    let mode = Arc::new(StdMutex::new(ProviderMode::LoginRequired));
    let acquires = Arc::new(AtomicUsize::new(0));
    let login_pause = Arc::new(LoginPauseCoordinator::new());
    let diags = Arc::new(StdMutex::new(Vec::new()));
    let client = counting_client(&clock, mode.clone(), acquires.clone(), login_pause.clone());
    let (events_tx, events_rx) = mpsc::unbounded_channel();
    let dials = Arc::new(AtomicUsize::new(0));
    let machine_id =
        MachineId::from_bytes(*uuid::Uuid::parse_str(TEST_MACHINE).unwrap().as_bytes()).unwrap();

    let mut reconnector = Box::pin(run_link_reconnector(
        ReconnectPorts {
            gateway: Arc::new(CountingDialer(dials.clone())),
            clock: Arc::new(clock.clone()),
            diagnostics: Arc::new(RecordingDiagnostics(diags.clone())),
            login_pause: login_pause.clone(),
        },
        machine_id,
        ReconnectTicketSource::Central {
            client,
            scope: TicketScope {
                machine_id: TEST_MACHINE.parse().unwrap(),
                workspace_ids: None,
            },
        },
        ConnectionNumber(1),
        events_rx,
    ));

    events_tx
        .send(LinkLifecycleEvent::ConnectionLost(ConnectionNumber(1)))
        .unwrap();
    assert!(futures_util::poll!(&mut reconnector).is_pending());
    assert_eq!(acquires.load(Ordering::SeqCst), 1);
    assert!(login_pause.is_paused());
    assert_eq!(diags.lock().unwrap().len(), 1);

    clock.advance(Duration::from_secs(55));
    assert!(futures_util::poll!(&mut reconnector).is_pending());
    assert_eq!(acquires.load(Ordering::SeqCst), 1);

    *mode.lock().unwrap() = ProviderMode::Issue;
    clock.advance(Duration::from_secs(5));
    assert!(futures_util::poll!(&mut reconnector).is_pending());
    assert_eq!(acquires.load(Ordering::SeqCst), 2);
    assert_eq!(dials.load(Ordering::SeqCst), 1);
    events_tx
        .send(LinkLifecycleEvent::TicketAccepted(ConnectionNumber(2)))
        .unwrap();
    assert!(futures_util::poll!(&mut reconnector).is_pending());
    assert_eq!(login_pause.status(), LoginPauseStatus::Active);
}

#[tokio::test]
async fn fallback_probes_follow_60_120_240_300_without_marker_and_recover_when_login_returns() {
    let clock = ManualLinkClock::at_unix_ms(START_MS);
    let mode = Arc::new(StdMutex::new(ProviderMode::LoginRequired));
    let acquires = Arc::new(AtomicUsize::new(0));
    let login_pause = Arc::new(LoginPauseCoordinator::new());
    let diags = Arc::new(StdMutex::new(Vec::new()));
    let client = counting_client(&clock, mode.clone(), acquires.clone(), login_pause.clone());

    let (_ask, asked) = mpsc::channel(1);
    let (presented_tx, mut presented_rx) = mpsc::unbounded_channel();
    let (events_tx, events_rx) = mpsc::unbounded_channel();
    let mut worker = Box::pin(keep_ticket_fresh(
        client,
        Arc::new(RecordingDiagnostics(diags.clone())),
        Arc::new(clock.clone()),
        TicketScope {
            machine_id: TEST_MACHINE.parse().unwrap(),
            workspace_ids: None,
        },
        START_MS,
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

    assert!(futures_util::poll!(&mut worker).is_pending());
    assert_eq!(acquires.load(Ordering::SeqCst), 1);
    assert_eq!(diags.lock().unwrap().len(), 1);

    let mut expected_calls = 1;
    for secs in [60_u64, 120, 240, 300, 300] {
        clock.advance(Duration::from_secs(secs) - Duration::from_millis(1));
        assert!(futures_util::poll!(&mut worker).is_pending());
        assert_eq!(acquires.load(Ordering::SeqCst), expected_calls);

        clock.advance(Duration::from_millis(1));
        assert!(futures_util::poll!(&mut worker).is_pending());
        expected_calls += 1;
        assert_eq!(acquires.load(Ordering::SeqCst), expected_calls);
        assert_eq!(diags.lock().unwrap().len(), 1);
    }

    *mode.lock().unwrap() = ProviderMode::Issue;
    clock.advance(Duration::from_secs(300));
    assert!(futures_util::poll!(&mut worker).is_pending());
    assert_eq!(acquires.load(Ordering::SeqCst), expected_calls + 1);
    assert_eq!(login_pause.status(), LoginPauseStatus::Active);
    assert_eq!(presented_rx.try_recv().unwrap().as_bytes(), b"ticket-1");
}
