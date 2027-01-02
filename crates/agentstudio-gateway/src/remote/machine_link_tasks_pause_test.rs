//! C10(2) & C10(3): Deterministic pause handoff across `Connected` and
//! `AwaitingTicket`, forced wake-vs-loss contention (both winners, `dial.lock()`
//! pre-dispatch cancel vs post-dispatch cancel, both guard-drop orders),
//! unrelated loss, `AwaitingTicket`/stale loss preserving `Pending`, and initial
//! admission seeding with no synthetic `RenewalEvent::Online`.

use std::collections::VecDeque;
use std::sync::{
    Arc, Mutex as StdMutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use super::*;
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
        login_pause::{BrokerDialPermit, LoginPauseCoordinator, LoginPauseStatus},
        person_link_settings::{
            CredentialAcquisitionError, CredentialFuture, PersonBearerToken,
            PersonLinkSettings as CorePersonLinkSettings, PersonLinkUrl as CorePersonLinkUrl,
            PersonUpgradeCredential as CoreUpgradeCredential, PersonUpgradeCredentialProvider,
            UpgradeAttemptOutcome,
        },
    },
};
use agentstudio_link_quiche::ManualLinkClock;
use central_link_protocol::{
    CentralCall, CentralLinkRpc, CorrelationId, DataFrame, FrameDirection, LinkFrame,
    TypedCallResult, decode_text, encode_text,
    person_link_rpc::{
        IssueMachineCapabilityTicketResult, IssueMachineCapabilityTicketRpc,
        IssuedMachineCapabilityTicket, ListPersonSessionsRpc, PersonSessionPage,
    },
};
use fleet_rpc::Envelope;
use futures_util::future::BoxFuture;
use tokio::sync::Notify;
use zeroize::Zeroizing;

const START_MS: u64 = 1_796_691_000_000;
const TEST_ORG: &str = "01938a3e-7c2d-7a11-8b22-334455667731";
const TEST_MACHINE: &str = "01938a3e-7c2d-7a11-8b22-334455667741";
const TEST_WORKSPACE: &str = "01938a3e-7c2d-7a11-8b22-334455667755";

enum BrokerStep {
    Issue,
    LoginRequired,
    Transient,
    HoldThenIssue(Arc<Notify>),
    HoldThenTransient(Arc<Notify>),
}

struct ScriptedBroker {
    steps: Arc<StdMutex<VecDeque<BrokerStep>>>,
    acquires: Arc<AtomicUsize>,
    token_seq: u64,
    login_pause: Arc<LoginPauseCoordinator>,
}

impl PersonUpgradeCredentialProvider<CorePersonLinkUrl> for ScriptedBroker {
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
        let steps = self.steps.clone();
        let acquires = self.acquires.clone();
        let login_pause = self.login_pause.clone();
        self.token_seq += 1;
        let token = format!("jwt.{}", self.token_seq);
        let url = url.clone();
        Box::pin(async move {
            acquires.fetch_add(1, Ordering::SeqCst);
            if let BrokerDialPermit::Wake(id) = permit {
                login_pause.mark_renewal_wake_dispatched(id);
            }
            let cred = || {
                Ok(CoreUpgradeCredential::new(
                    url,
                    PersonBearerToken::parse(&token).unwrap(),
                ))
            };
            let step = steps
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(BrokerStep::Issue);
            match step {
                BrokerStep::Issue => cred(),
                BrokerStep::LoginRequired => Err(CredentialAcquisitionError::LoginRequired {
                    marker_at_attempt: None,
                }),
                BrokerStep::Transient => Err(CredentialAcquisitionError::ProviderUnavailable),
                BrokerStep::HoldThenIssue(gate) => {
                    gate.notified().await;
                    cred()
                }
                BrokerStep::HoldThenTransient(gate) => {
                    gate.notified().await;
                    Err(CredentialAcquisitionError::ProviderUnavailable)
                }
            }
        })
    }
}

#[derive(Clone)]
struct OneShotTransport {
    clock: ManualLinkClock,
    issued: Arc<AtomicUsize>,
}

struct OneShotSocket {
    clock: ManualLinkClock,
    issued: Arc<AtomicUsize>,
    reply: Option<String>,
    served: bool,
}

impl CentralTextSocket for OneShotSocket {
    fn send_text(&mut self, text: String) -> BoxFuture<'_, Result<(), CentralSocketError>> {
        if self.served {
            return Box::pin(async { Err(CentralSocketError::Closed) });
        }
        self.served = true;
        let Ok(LinkFrame::Data(DataFrame::CallCentral {
            correlation_id,
            request,
        })) = decode_text(&text, FrameDirection::ToCentral)
        else {
            panic!("expected Central call");
        };
        let reply = match *request {
            CentralCall::IssueMachineCapabilityTicket(envelope) => {
                let seq = self.issued.fetch_add(1, Ordering::SeqCst) + 1;
                IssueMachineCapabilityTicketRpc::reply(Envelope {
                    target: envelope.target,
                    body: IssueMachineCapabilityTicketResult::Issued {
                        ticket: IssuedMachineCapabilityTicket {
                            token: format!("ticket-{seq}"),
                            kid: TEST_WORKSPACE.parse().unwrap(),
                            expires_at_ms: self.clock.now_unix_ms() + 300_000,
                            workspace_ids: vec![TEST_WORKSPACE.parse().unwrap()],
                        },
                    },
                })
            }
            CentralCall::ListPersonSessions(envelope) => ListPersonSessionsRpc::reply(Envelope {
                target: envelope.target,
                body: PersonSessionPage {
                    sessions: vec![],
                    next: None,
                },
            }),
            _ => panic!("unexpected call"),
        };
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

impl CentralWebSocketTransport for OneShotTransport {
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
                socket: Box::new(OneShotSocket {
                    clock,
                    issued,
                    reply: None,
                    served: false,
                }),
            })
        })
    }
}

impl CorrelationIdIssuer for OneShotTransport {
    fn next_correlation_id(&self, ms: u64) -> CorrelationId {
        CorrelationId::mint(uuid::Timestamp::from_unix(uuid::NoContext, ms / 1000, 0))
    }
}

struct RecordingDialer {
    next_conn: Arc<AtomicUsize>,
    dials: Arc<AtomicUsize>,
}

impl LinkDialer for RecordingDialer {
    fn dial_introduced(
        &self,
        _: MachineId,
        _: WorkspaceTicketBytes,
    ) -> BoxFuture<'_, Result<ConnectionNumber, LinkDialError>> {
        self.dials.fetch_add(1, Ordering::SeqCst);
        let conn = self.next_conn.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move { Ok(ConnectionNumber(u64::try_from(conn).unwrap())) })
    }

    fn send_command(&self, _: GatewayCommand) {}
}

struct PairHarness {
    clock: ManualLinkClock,
    login_pause: Arc<LoginPauseCoordinator>,
    acquires: Arc<AtomicUsize>,
    dials: Arc<AtomicUsize>,
    client: Arc<CorePersonLinkClient<CorePersonLinkUrl>>,
    renewal_events: mpsc::UnboundedSender<RenewalEvent>,
    lifecycle_events: mpsc::UnboundedSender<LinkLifecycleEvent>,
    presented_rx: mpsc::UnboundedReceiver<WorkspaceTicketBytes>,
    _refresh_tx: mpsc::Sender<()>,
}

impl PairHarness {
    fn acquires(&self) -> usize {
        self.acquires.load(Ordering::SeqCst)
    }
    fn dials(&self) -> usize {
        self.dials.load(Ordering::SeqCst)
    }
    fn lose(&self, conn: u64) {
        self.lifecycle_events
            .send(LinkLifecycleEvent::ConnectionLost(ConnectionNumber(conn)))
            .unwrap();
    }
}

type BoxTask = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;

fn build_pair(
    initial_connection: ConnectionNumber,
    steps: Vec<BrokerStep>,
) -> (PairHarness, BoxTask, BoxTask) {
    let clock = ManualLinkClock::at_unix_ms(START_MS);
    let login_pause = Arc::new(LoginPauseCoordinator::new());
    let (acquires, dials) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let url = CorePersonLinkUrl::parse(&format!(
        "wss://central.example/v1/organizations/{TEST_ORG}/ws/cli"
    ))
    .unwrap();
    let transport = Arc::new(OneShotTransport {
        clock: clock.clone(),
        issued: Arc::new(AtomicUsize::new(0)),
    });
    let client = Arc::new(CorePersonLinkClient::new(
        CorePersonLinkSettings {
            url,
            provider: Box::new(ScriptedBroker {
                steps: Arc::new(StdMutex::new(steps.into())),
                acquires: acquires.clone(),
                token_seq: 0,
                login_pause: login_pause.clone(),
            }),
        },
        Arc::new(clock.clone()),
        transport.clone(),
        transport,
    ));
    let (refresh_tx, refresh_rx) = mpsc::channel(4);
    let (presented_tx, presented_rx) = mpsc::unbounded_channel();
    let (renewal_events, renewal_rx) = mpsc::unbounded_channel();
    let (lifecycle_events, lifecycle_rx) = mpsc::unbounded_channel();
    let scope = TicketScope {
        machine_id: TEST_MACHINE.parse().unwrap(),
        workspace_ids: None,
    };
    let renewal = Box::pin(keep_ticket_fresh(
        client.clone(),
        Arc::new(NoopDiagnosticSink),
        Arc::new(clock.clone()),
        scope.clone(),
        START_MS + 300_000,
        refresh_rx,
        RenewalLink {
            initial_connection,
            login_pause: login_pause.clone(),
            role: RenewalRole::Primary,
            events: renewal_rx,
            present: Box::new(move |ticket| {
                let _ = presented_tx.send(ticket);
            }),
        },
    ));
    let machine_id =
        MachineId::from_bytes(*uuid::Uuid::parse_str(TEST_MACHINE).unwrap().as_bytes()).unwrap();
    let next_conn = Arc::new(AtomicUsize::new(
        usize::try_from(initial_connection.0 + 1).unwrap(),
    ));
    let reconnector = Box::pin(run_link_reconnector(
        ReconnectPorts {
            gateway: Arc::new(RecordingDialer {
                next_conn,
                dials: dials.clone(),
            }),
            clock: Arc::new(clock.clone()),
            diagnostics: Arc::new(NoopDiagnosticSink),
            login_pause: login_pause.clone(),
        },
        machine_id,
        ReconnectTicketSource::Central {
            client: client.clone(),
            scope,
        },
        initial_connection,
        lifecycle_rx,
    ));
    let harness = PairHarness {
        clock,
        login_pause,
        acquires,
        dials,
        client,
        renewal_events,
        lifecycle_events,
        presented_rx,
        _refresh_tx: refresh_tx,
    };
    (harness, renewal, reconnector)
}

#[tokio::test]
async fn connection_lost_from_connected_while_paused_inherits_remaining_forty_seconds_without_immediate_broker_call()
 {
    let (h, mut renewal, mut reconnector) = build_pair(
        ConnectionNumber(1),
        vec![BrokerStep::LoginRequired, BrokerStep::Issue],
    );
    assert!(futures_util::poll!(&mut renewal).is_pending());
    assert!(futures_util::poll!(&mut reconnector).is_pending());

    h.clock.advance(Duration::from_secs(270));
    assert!(futures_util::poll!(&mut renewal).is_pending());
    assert_eq!(h.acquires.load(Ordering::SeqCst), 1);
    assert!(h.login_pause.is_paused());

    h.clock.advance(Duration::from_secs(20));
    h.renewal_events.send(RenewalEvent::Offline).unwrap();
    h.lose(1);
    assert!(futures_util::poll!(&mut renewal).is_pending());
    assert!(futures_util::poll!(&mut reconnector).is_pending());
    assert_eq!((h.acquires(), h.dials()), (1, 0));

    h.clock.advance(Duration::from_millis(39_999));
    assert!(futures_util::poll!(&mut reconnector).is_pending());
    assert_eq!(h.acquires(), 1);

    h.clock.advance(Duration::from_millis(1));
    assert!(futures_util::poll!(&mut reconnector).is_pending());
    assert_eq!((h.acquires(), h.dials()), (2, 1));
    h.lifecycle_events
        .send(LinkLifecycleEvent::TicketAccepted(ConnectionNumber(2)))
        .unwrap();
    assert!(futures_util::poll!(&mut reconnector).is_pending());
    assert_eq!(h.login_pause.status(), LoginPauseStatus::Active);
}

#[tokio::test]
async fn connection_lost_from_awaiting_ticket_while_paused_inherits_remaining_forty_seconds_without_immediate_broker_call()
 {
    let (h, _renewal, mut reconnector) = build_pair(
        ConnectionNumber(1),
        vec![
            BrokerStep::Issue,
            BrokerStep::LoginRequired,
            BrokerStep::Issue,
        ],
    );
    assert!(futures_util::poll!(&mut reconnector).is_pending());

    h.lose(1);
    assert!(futures_util::poll!(&mut reconnector).is_pending());
    assert_eq!((h.acquires(), h.dials()), (1, 1));

    h.lifecycle_events
        .send(LinkLifecycleEvent::TicketRefused(ConnectionNumber(2)))
        .unwrap();
    assert!(futures_util::poll!(&mut reconnector).is_pending());
    h.clock.advance(Duration::from_secs(1));
    assert!(futures_util::poll!(&mut reconnector).is_pending());
    assert_eq!(h.acquires(), 2);
    assert!(h.login_pause.is_paused());

    h.clock.advance(Duration::from_secs(20));
    h.lose(2);
    assert!(futures_util::poll!(&mut reconnector).is_pending());
    assert_eq!((h.acquires(), h.dials()), (2, 1));

    h.clock.advance(Duration::from_millis(39_999));
    assert!(futures_util::poll!(&mut reconnector).is_pending());
    assert_eq!(h.acquires(), 2);

    h.clock.advance(Duration::from_millis(1));
    assert!(futures_util::poll!(&mut reconnector).is_pending());
    assert_eq!((h.acquires(), h.dials()), (3, 2));
}

#[tokio::test]
async fn wake_vs_loss_contention_reconnector_wins_dispatches_one_broker_call() {
    let (h, mut renewal, mut reconnector) = build_pair(
        ConnectionNumber(1),
        vec![BrokerStep::Issue, BrokerStep::Issue],
    );
    assert!(futures_util::poll!(&mut renewal).is_pending());
    assert!(futures_util::poll!(&mut reconnector).is_pending());

    h.login_pause.wake_now();
    h.lose(1);
    assert!(futures_util::poll!(&mut reconnector).is_pending());
    assert!(futures_util::poll!(&mut renewal).is_pending());
    assert_eq!((h.acquires(), h.dials()), (1, 1));
}

#[tokio::test]
async fn wake_vs_loss_contention_renewal_cancelled_on_dial_lock_transfers_immediately_with_one_broker_call()
 {
    let lock_gate = Arc::new(Notify::new());
    let (h, mut renewal, mut reconnector) = build_pair(
        ConnectionNumber(1),
        vec![
            BrokerStep::HoldThenIssue(lock_gate.clone()),
            BrokerStep::Issue,
        ],
    );
    assert!(futures_util::poll!(&mut renewal).is_pending());
    assert!(futures_util::poll!(&mut reconnector).is_pending());

    let mut lock_holder = Box::pin(h.client.list_person_sessions(None));
    assert!(futures_util::poll!(&mut lock_holder).is_pending());
    assert_eq!(h.acquires(), 1);

    h.login_pause.wake_now();
    assert!(futures_util::poll!(&mut renewal).is_pending());
    assert_eq!(h.acquires(), 1);

    h.lose(1);
    assert!(futures_util::poll!(&mut reconnector).is_pending());
    assert_eq!(h.dials(), 0);

    h.renewal_events.send(RenewalEvent::Offline).unwrap();
    assert!(futures_util::poll!(&mut renewal).is_pending());
    lock_gate.notify_waiters();
    assert!(lock_holder.await.is_ok());

    assert!(futures_util::poll!(&mut reconnector).is_pending());
    assert_eq!((h.acquires(), h.dials()), (2, 1));
}

#[tokio::test]
async fn wake_vs_loss_contention_renewal_cancelled_post_dispatch_schedules_one_second_recovery() {
    let broker_gate = Arc::new(Notify::new());
    let (h, mut renewal, mut reconnector) = build_pair(
        ConnectionNumber(1),
        vec![
            BrokerStep::HoldThenTransient(broker_gate),
            BrokerStep::Issue,
        ],
    );
    assert!(futures_util::poll!(&mut renewal).is_pending());
    assert!(futures_util::poll!(&mut reconnector).is_pending());

    h.login_pause.wake_now();
    assert!(futures_util::poll!(&mut renewal).is_pending());
    assert_eq!(h.acquires(), 1);

    h.lose(1);
    assert!(futures_util::poll!(&mut reconnector).is_pending());

    h.renewal_events.send(RenewalEvent::Offline).unwrap();
    assert!(futures_util::poll!(&mut renewal).is_pending());
    assert!(futures_util::poll!(&mut reconnector).is_pending());
    assert_eq!((h.acquires(), h.dials()), (1, 0));

    h.clock.advance(Duration::from_millis(999));
    assert!(futures_util::poll!(&mut reconnector).is_pending());
    assert_eq!(h.acquires(), 1);
    h.clock.advance(Duration::from_millis(1));
    assert!(futures_util::poll!(&mut reconnector).is_pending());
    assert_eq!((h.acquires(), h.dials()), (2, 1));
}

#[tokio::test]
async fn wake_vs_loss_guard_dropped_before_delayed_connection_lost_schedules_one_second_recovery() {
    let (h, mut renewal, mut reconnector) = build_pair(
        ConnectionNumber(1),
        vec![BrokerStep::Transient, BrokerStep::Issue],
    );
    assert!(futures_util::poll!(&mut renewal).is_pending());
    assert!(futures_util::poll!(&mut reconnector).is_pending());

    h.login_pause.wake_now();
    assert!(futures_util::poll!(&mut renewal).is_pending());
    assert_eq!(h.acquires(), 1);

    h.renewal_events.send(RenewalEvent::Offline).unwrap();
    h.lose(1);
    assert!(futures_util::poll!(&mut renewal).is_pending());
    assert!(futures_util::poll!(&mut reconnector).is_pending());
    assert_eq!((h.acquires(), h.dials()), (1, 0));

    h.clock.advance(Duration::from_secs(1));
    assert!(futures_util::poll!(&mut reconnector).is_pending());
    assert_eq!((h.acquires(), h.dials()), (2, 1));
}

#[tokio::test]
async fn unrelated_connection_lost_and_awaiting_ticket_or_stale_loss_preserve_pending_wake() {
    let (h, _renewal, mut reconnector) = build_pair(ConnectionNumber(2), vec![BrokerStep::Issue]);
    assert!(futures_util::poll!(&mut reconnector).is_pending());
    h.login_pause.wake_now();
    let guard = h
        .login_pause
        .try_claim_renewal_wake(ConnectionNumber(1))
        .unwrap();
    h.login_pause
        .mark_renewal_wake_dispatched(guard.attempt_id());
    drop(guard);
    h.lose(2);
    assert!(futures_util::poll!(&mut reconnector).is_pending());
    assert_eq!((h.acquires(), h.dials()), (1, 1));

    let (h, _renewal, mut reconnector) = build_pair(
        ConnectionNumber(1),
        vec![BrokerStep::Issue, BrokerStep::Issue],
    );
    assert!(futures_util::poll!(&mut reconnector).is_pending());
    h.lose(1);
    assert!(futures_util::poll!(&mut reconnector).is_pending());
    assert_eq!(h.acquires(), 1);

    h.login_pause.wake_now();
    h.lose(1);
    h.lose(2);
    assert!(futures_util::poll!(&mut reconnector).is_pending());
    assert_eq!((h.acquires(), h.dials()), (2, 2));
}

#[tokio::test]
async fn initial_admission_connection_seeds_renewal_without_synthetic_online_event() {
    let (mut h, mut renewal, _reconnector) =
        build_pair(ConnectionNumber(7), vec![BrokerStep::Issue]);
    assert!(futures_util::poll!(&mut renewal).is_pending());

    h.login_pause.wake_now();
    assert!(futures_util::poll!(&mut renewal).is_pending());
    assert_eq!(h.acquires.load(Ordering::SeqCst), 1);
    assert_eq!(h.presented_rx.try_recv().unwrap().as_bytes(), b"ticket-1");
}
