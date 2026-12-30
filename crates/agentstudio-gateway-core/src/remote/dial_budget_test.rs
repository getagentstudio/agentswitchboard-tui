//! One client and one address table survive each generated history. Only Central,
//! its credential provider and the clock are scripted.
use super::*;
use crate::manual_clock_test::ManualLinkClock;
use crate::ports::central_transport::CentralUpgradeResponse;
use crate::remote::{
    central_session_list::CentralListError,
    link_session_addresses::{LinkSessionAddresses, ReplaceableLinkSessions},
    person_link_session_list::{PersonLinkSessionList, tests::summary},
    person_link_settings::{CredentialFuture, PersonBearerToken, PersonUpgradeCredential},
};
use crate::session::gateway_scope::{GatewayScope, SessionRoutes};
use agentstudio_gateway_contract::session_contract::{EndpointRef, SessionRef};
use agentstudio_link_wire::SessionRef as LinkSessionRef;
use agentstudio_test_support::ReachTracker;
use futures_util::{FutureExt, future::BoxFuture};
use hegel::generators as gs;
use std::sync::Mutex as SyncMutex;
use zeroize::Zeroizing;

pub(super) const MACHINE: &str = "01938a3e-7c2d-7a11-8b22-334455667741";
const REQUIRED: [&str; 14] = [
    "timeout_acquire_credential",
    "timeout_dns_resolve",
    "timeout_tcp_connect",
    "timeout_tls_handshake",
    "timeout_websocket_upgrade",
    "timeout_call_limit",
    "spent_preserved_after_transport_timeout",
    "not_spent_after_acquire_timeout",
    "upgrade_refused_status",
    "idle_close_retry_succeeded",
    "connected_call_answered",
    "slow_dial_connected",
    "refresh_budget_page1_timeout",
    "refresh_budget_partial_walk_preserved",
];

/// Just inside the handshake's own limit, and past any limit it shared with the credential.
const SLOW_HANDSHAKE: Duration = Duration::from_millis(9_999);

#[derive(Clone, Copy, Debug)]
enum Operation {
    Acquire,
    Stall(TransportDialStage),
    Refuse(u16),
    Answer,
    SlowDial,
    IdleClose,
    NoReply,
    FirstPage,
    Partial,
}

struct Script {
    operation: Operation,
    token: u64,
    acquisitions: Vec<UpgradeAttemptOutcome>,
    connects: usize,
    calls: usize,
    approvals: approval_frames::Pages,
    generation: usize,
    latency: Duration,
}

#[derive(Clone)]
struct Peer {
    script: Arc<SyncMutex<Script>>,
    clock: ManualLinkClock,
}

fn credential(url: &PersonLinkUrl, token: u64) -> PersonUpgradeCredential {
    PersonUpgradeCredential::new(
        url.clone(),
        PersonBearerToken::parse(&token.to_string()).unwrap(),
    )
}

impl PersonUpgradeCredentialProvider for Peer {
    fn acquire<'a>(
        &'a mut self,
        url: &'a PersonLinkUrl,
        previous: UpgradeAttemptOutcome,
    ) -> CredentialFuture<'a> {
        let mut script = self.script.lock().unwrap();
        script.acquisitions.push(previous);
        if matches!(script.operation, Operation::Acquire) {
            return Box::pin(std::future::pending());
        }
        let value = credential(url, script.token);
        let slow = matches!(script.operation, Operation::SlowDial);
        let wait = Duration::from_secs(if slow { 16 } else { 0 });
        let arrives = self.clock.sleep_until(self.clock.now().after(wait));
        Box::pin(async move {
            arrives.await;
            Ok(value)
        })
    }
}

impl CorrelationIdIssuer for Peer {
    fn next_correlation_id(&self, ms: u64) -> CorrelationId {
        CorrelationId::mint(uuid::Timestamp::from_unix(uuid::NoContext, ms / 1000, 0))
    }
}

impl CentralWebSocketTransport for Peer {
    fn connect<'a>(
        &'a self,
        _: &'a str,
        _: Zeroizing<Vec<u8>>,
        stage: &'a DialStageSlot,
    ) -> BoxFuture<'a, Result<CentralUpgradeResponse, CentralTransportError>> {
        Box::pin(async move {
            let (operation, attempt, latency) = {
                let mut script = self.script.lock().unwrap();
                script.connects += 1;
                (script.operation, script.connects, script.latency)
            };
            match operation {
                Operation::Stall(at) => {
                    stage.record_transport_stage(at);
                    return std::future::pending().await;
                }
                Operation::Refuse(status) => return Err(CentralTransportError::HttpStatus(status)),
                Operation::NoReply => self.clock.advance(latency),
                Operation::SlowDial => {
                    let opens = self.clock.now().after(SLOW_HANDSHAKE);
                    self.clock.sleep_until(opens).await;
                }
                _ => {}
            }
            Ok(CentralUpgradeResponse {
                status_code: 101,
                subprotocol_headers: vec![b"switchboard.v1".to_vec()],
                socket: Box::new(Socket {
                    peer: self.clone(),
                    reply: None,
                    close_on_reuse: matches!(operation, Operation::IdleClose) && attempt == 1,
                }),
            })
        })
    }
}

struct Socket {
    peer: Peer,
    reply: Option<String>,
    close_on_reuse: bool,
}

fn response_page(generation: usize, more: bool) -> PersonSessionPage {
    let row = summary(generation, MACHINE, "seen");
    let next = more.then(|| PersonSessionCursor {
        registered_at: row.registered_at.clone(),
        central_session_id: row.central_session_id.clone(),
    });
    PersonSessionPage {
        sessions: vec![row],
        next,
    }
}

impl CentralTextSocket for Socket {
    fn send_text(&mut self, text: String) -> BoxFuture<'_, Result<(), CentralSocketError>> {
        Box::pin(async move {
            let Ok(LinkFrame::Data(DataFrame::CallCentral {
                correlation_id,
                request,
            })) = decode_text(&text, FrameDirection::ToCentral)
            else {
                panic!("expected Central call")
            };
            if let CentralCall::ListPersonApprovals(list) = *request {
                let mut script = self.peer.script.lock().unwrap();
                script
                    .approvals
                    .queue(correlation_id, list.target, list.body.cursor);
                return Ok(());
            }
            let CentralCall::ListPersonSessions(request) = *request else {
                panic!("expected list")
            };
            let mut script = self.peer.script.lock().unwrap();
            script.calls += 1;
            if self.close_on_reuse && script.calls == 2 {
                return Err(CentralSocketError::Closed);
            }
            let more = matches!(script.operation, Operation::Partial);
            if more && script.calls == 1 {
                self.peer.clock.advance(script.latency);
            }
            if matches!(script.operation, Operation::NoReply | Operation::FirstPage)
                || (more && script.calls >= 2)
            {
                return Ok(());
            }
            let reply = ListPersonSessionsRpc::reply(Envelope {
                target: request.target,
                body: response_page(script.generation, more),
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
            Ok(())
        })
    }

    fn recv_text(&mut self) -> BoxFuture<'_, Result<String, CentralSocketError>> {
        match self.reply.take().or_else(|| {
            self.peer
                .script
                .lock()
                .unwrap()
                .approvals
                .frames
                .pop_front()
        }) {
            Some(reply) => Box::pin(async move { Ok(reply) }),
            None => Box::pin(std::future::pending()),
        }
    }
}

pub(super) fn target(id: &str) -> SessionRef {
    SessionRef {
        endpoint: EndpointRef {
            service_id: "01900000-0000-7000-8000-000000000050".into(),
            endpoint_id: "claude-local".into(),
        },
        session_id: id.to_owned(),
    }
}

async fn at_deadline<F: Future>(
    work: F,
    clock: &ManualLinkClock,
    remaining: Duration,
) -> F::Output {
    let mut work = std::pin::pin!(work);
    assert!(futures_util::poll!(&mut work).is_pending());
    let tick = Duration::from_millis(1);
    clock.advance(remaining - tick);
    assert!(futures_util::poll!(&mut work).is_pending());
    clock.advance(tick);
    work.now_or_never().expect("did not expire at the deadline")
}

fn stage_expectation(stage: TransportDialStage) -> (DialStage, &'static str) {
    match stage {
        TransportDialStage::DnsResolve => (DialStage::DnsResolve, "timeout_dns_resolve"),
        TransportDialStage::TcpConnect => (DialStage::TcpConnect, "timeout_tcp_connect"),
        TransportDialStage::TlsHandshake => (DialStage::TlsHandshake, "timeout_tls_handshake"),
        TransportDialStage::WebSocketUpgrade => {
            (DialStage::WebSocketUpgrade, "timeout_websocket_upgrade")
        }
    }
}

pub(super) struct History {
    peer: Peer,
    pub(super) client: Arc<CentralPersonLinkClient>,
    list: PersonLinkSessionList,
    addresses: ReplaceableLinkSessions,
    previous: UpgradeAttemptOutcome,
    spent: Vec<u64>,
    seen: Option<u64>,
    reported_503: bool,
}

impl History {
    pub(super) fn with_approval_pages(pages: approval_frames::Pages) -> Self {
        let history = Self::new(1);
        history.peer.script.lock().unwrap().approvals = pages;
        history
    }

    pub(super) fn now(&self) -> LinkInstant {
        self.peer.clock.now()
    }

    pub(super) fn approval_pages_sent(&self) -> usize {
        self.peer.script.lock().unwrap().approvals.sent
    }

    pub(super) fn assert_dials(&self, expected: usize) {
        let script = self.peer.script.lock().unwrap();
        assert_eq!(script.connects, expected);
        assert_eq!(script.acquisitions.len(), expected);
    }

    fn new(token: u64) -> Self {
        let peer = Peer {
            clock: ManualLinkClock::at_unix_ms(1_796_691_000_000),
            script: Arc::new(SyncMutex::new(Script {
                operation: Operation::Answer,
                token,
                acquisitions: vec![],
                connects: 0,
                calls: 0,
                approvals: Default::default(),
                generation: 1,
                latency: Duration::ZERO,
            })),
        };
        let client = Arc::new(CentralPersonLinkClient::new(PersonLinkSettings {
            url: PersonLinkUrl::parse("wss://central.example/v1/organizations/01938a3e-7c2d-7a11-8b22-334455667731/ws/cli").unwrap(),
            provider: Box::new(peer.clone()),
        }, Arc::new(peer.clock.clone()), Arc::new(peer.clone()), Arc::new(peer.clone())));
        let addresses = ReplaceableLinkSessions::new([(
            target("unseen"),
            LinkSessionRef {
                session_id: "unseen".into(),
                history: 7,
            },
        )]);
        let list = PersonLinkSessionList::new(
            client.clone(),
            addresses.clone(),
            SessionRoutes {
                scope: GatewayScope::machine(
                    target("seen").endpoint.service_id,
                    ["claude-local".to_owned()].into(),
                )
                .unwrap(),
            },
            MACHINE.parse().unwrap(),
            Arc::new(peer.clock.clone()),
        );
        Self {
            peer,
            client,
            list,
            addresses,
            previous: UpgradeAttemptOutcome::Initial,
            spent: vec![],
            seen: None,
            reported_503: false,
        }
    }

    async fn step(
        &mut self,
        operation: Operation,
        generation: usize,
        latency: Duration,
        reach: &mut ReachTracker,
    ) {
        // A provider refresh closes the cached socket but must preserve spend and outcome history.
        let refresh = self.client.update_provider(Box::new(self.peer.clone()));
        assert!(refresh.await);
        let token = {
            let mut script = self.peer.script.lock().unwrap();
            script.operation = operation;
            script.acquisitions.clear();
            script.connects = 0;
            script.calls = 0;
            script.generation = generation;
            script.latency = latency;
            script.token
        };
        let clock = &self.peer.clock;
        let mut acquisitions = vec![self.previous];
        let mut reservations = 1;
        let mut expected_calls = 0;
        let mut socket_open = false;
        let mut outcome = UpgradeAttemptOutcome::LinkLost;
        let label = match operation {
            Operation::Acquire => {
                reservations = 0;
                outcome = self.previous;
                let dial = self.client.list_person_sessions(None);
                let expired = at_deadline(dial, clock, Duration::from_secs(21)).await;
                let stage = DialStage::AcquireCredential;
                assert_eq!(expired, Err(PersonLinkError::DialTimedOut { stage }));
                "timeout_acquire_credential"
            }
            Operation::Stall(at) => {
                outcome = UpgradeAttemptOutcome::TransportOrTimeout;
                let dial = self.client.list_person_sessions(None);
                let expired = at_deadline(dial, clock, Duration::from_secs(10)).await;
                let (stage, label) = stage_expectation(at);
                assert_eq!(expired, Err(PersonLinkError::DialTimedOut { stage }));
                label
            }
            Operation::Refuse(status) => {
                let refused = self.client.list_person_sessions(None).await;
                assert_eq!(refused, Err(PersonLinkError::UpgradeRefused { status }));
                outcome = if status == 503 {
                    let already_reported = std::mem::replace(&mut self.reported_503, true);
                    if already_reported {
                        UpgradeAttemptOutcome::Initial
                    } else {
                        UpgradeAttemptOutcome::CentralUnavailable503
                    }
                } else {
                    UpgradeAttemptOutcome::UpgradeRefused { status }
                };
                "upgrade_refused_status"
            }
            Operation::Answer | Operation::IdleClose => {
                assert_eq!(
                    self.client.list_person_sessions(None).await,
                    Ok(response_page(generation, false))
                );
                socket_open = true;
                expected_calls = 1;
                if matches!(operation, Operation::IdleClose) {
                    self.peer.script.lock().unwrap().token = token.wrapping_add(1);
                    acquisitions.push(UpgradeAttemptOutcome::LinkLost);
                    reservations = 2;
                    expected_calls = 3;
                    assert_eq!(
                        self.client.list_person_sessions(None).await,
                        Ok(response_page(generation, false))
                    );
                    "idle_close_retry_succeeded"
                } else {
                    "connected_call_answered"
                }
            }
            Operation::SlowDial => {
                let mut dial = std::pin::pin!(self.client.list_person_sessions(None));
                assert!(futures_util::poll!(&mut dial).is_pending());
                clock.advance(Duration::from_secs(16));
                let answer = at_deadline(dial, clock, SLOW_HANDSHAKE).await;
                assert_eq!(answer, Ok(response_page(generation, false)));
                (socket_open, expected_calls) = (true, 1);
                "slow_dial_connected"
            }
            Operation::NoReply => {
                expected_calls = 1;
                let call = self.client.list_person_sessions(None);
                let expired = at_deadline(call, clock, Duration::from_secs(30)).await;
                assert_eq!(expired, Err(PersonLinkError::TimedOut));
                "timeout_call_limit"
            }
            Operation::FirstPage => {
                expected_calls = 1;
                assert_eq!(
                    at_deadline(self.list.refresh(None), clock, Duration::from_secs(20)).await,
                    Err(CentralListError::Unreachable(
                        "session list refresh timed out".into()
                    ))
                );
                "refresh_budget_page1_timeout"
            }
            Operation::Partial => {
                expected_calls = 3;
                reservations = 2;
                acquisitions.push(UpgradeAttemptOutcome::LinkLost);
                let mut refresh = std::pin::pin!(self.list.refresh(None));
                assert!(futures_util::poll!(&mut refresh).is_pending());
                self.peer.script.lock().unwrap().token = token.wrapping_add(1);
                clock.advance(Duration::from_secs(8));
                let reply = at_deadline(refresh, clock, Duration::from_secs(12) - latency)
                    .await
                    .unwrap();
                assert!(reply.partial);
                let [row] = reply.sessions.as_slice() else {
                    panic!("expected the first page only")
                };
                assert_eq!(row.session_id, "seen");
                assert_eq!(row.title, format!("parser {generation}"));
                assert_eq!(row.endpoint, Some(target("seen").endpoint));
                self.seen = Some(generation.try_into().unwrap());
                "refresh_budget_partial_walk_preserved"
            }
        };
        if expected_calls != 0 {
            self.reported_503 = false;
        }
        for offset in 0..reservations {
            self.spent.push(token.wrapping_add(offset));
        }
        self.previous = outcome;
        let mut script = self.peer.script.lock().unwrap();
        assert_eq!(script.acquisitions, acquisitions);
        assert_eq!(script.connects, usize::try_from(reservations).unwrap());
        assert_eq!(script.calls, expected_calls);
        script.token = token.wrapping_add(reservations);
        let owner = self.client.dial.try_lock().unwrap();
        assert_eq!(owner.previous, self.previous);
        assert_eq!(owner.reported_503, self.reported_503);
        assert_eq!(owner.socket.is_some(), socket_open);
        for &spent in &self.spent {
            assert!(
                owner
                    .ledger
                    .contains(&credential(self.client.target(), spent).digest())
            );
        }
        assert!(
            !owner
                .ledger
                .contains(&credential(self.client.target(), script.token).digest())
        );
        assert_eq!(
            self.addresses
                .link_session(&target("unseen"))
                .unwrap()
                .history,
            7
        );
        assert_eq!(
            self.addresses
                .link_session(&target("seen"))
                .map(|row| row.history),
            self.seen
        );
        reach.mark(label);
        match operation {
            Operation::Acquire => reach.mark("not_spent_after_acquire_timeout"),
            Operation::Stall(_) => reach.mark("spent_preserved_after_transport_timeout"),
            _ => {}
        }
    }
}

#[hegel::test(test_cases = 256)]
fn dial_and_refresh_match_the_history_after_every_operation(case: hegel::TestCase) {
    let mut history = History::new(case.draw(gs::integers::<u64>()));
    let mut reach = ReachTracker::new(&REQUIRED);
    let mut operations = vec![
        Operation::Acquire,
        Operation::Stall(TransportDialStage::DnsResolve),
        Operation::Stall(TransportDialStage::TcpConnect),
        Operation::Stall(TransportDialStage::TlsHandshake),
        Operation::Stall(TransportDialStage::WebSocketUpgrade),
        Operation::Refuse(503),
        Operation::Refuse(503),
        Operation::Refuse(case.draw(gs::integers::<u16>().min_value(300).max_value(599))),
        Operation::IdleClose,
        Operation::Answer,
        Operation::SlowDial,
        Operation::NoReply,
        Operation::FirstPage,
        Operation::Partial,
    ];
    for _ in 0..case.draw(gs::integers::<usize>().max_value(12)) {
        operations
            .push(operations[case.draw(gs::integers::<usize>().max_value(operations.len() - 1))]);
    }
    for operation in case.draw(gs::permutations(operations)) {
        let generation = case.draw(gs::integers::<usize>().min_value(1).max_value(65535));
        let latency = Duration::from_millis(case.draw(gs::integers::<u64>().max_value(9999)));
        history
            .step(operation, generation, latency, &mut reach)
            .now_or_never()
            .expect("unbounded wait");
    }
    reach.assert_all_reached();
}

#[tokio::test]
async fn pooled_socket_expires_at_45_seconds_since_last_answer() {
    let h = History::new(100);
    for (delay, connects) in [(0, 1), (44_999, 1), (45_000, 2)] {
        h.peer.clock.advance(Duration::from_millis(delay));
        h.peer.script.lock().unwrap().token += 1;
        assert_eq!(
            h.client.list_person_sessions(None).await,
            Ok(response_page(1, false))
        );
        assert_eq!(h.peer.script.lock().unwrap().connects, connects);
    }
}

#[tokio::test]
async fn stalled_reuse_redials_once_at_eight_seconds_inside_refresh_budget() {
    let h = History::new(100);
    h.list.refresh(None).await.unwrap();
    {
        let mut script = h.peer.script.lock().unwrap();
        script.operation = Operation::NoReply;
        script.token += 1;
    }
    let mut refresh = std::pin::pin!(h.list.refresh(None));
    assert!(futures_util::poll!(&mut refresh).is_pending());
    h.peer.clock.advance(Duration::from_millis(7_999));
    assert!(futures_util::poll!(&mut refresh).is_pending());
    assert_eq!(h.peer.script.lock().unwrap().connects, 1);
    h.peer.script.lock().unwrap().operation = Operation::Answer;
    h.peer.clock.advance(Duration::from_millis(1));
    let answer = refresh
        .now_or_never()
        .expect("fresh connection should have replied")
        .unwrap();
    assert_eq!(answer.sessions.len(), 1);
    let script = h.peer.script.lock().unwrap();
    assert_eq!((script.connects, script.calls), (2, 3));
}
