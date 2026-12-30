//! The router against a model of what a person sees: every call reaches exactly the machine
//! that owns its session, a machine that is away fails alone, and the screen's newest switch
//! wins across machines.
use super::*;
use crate::session::gateway_scope::{MachineScope, SessionEndpointResolver};
use agentstudio_gateway_contract::session_activity::Activity;
use agentstudio_gateway_contract::{
    session_command_wire::SessionCommandOutcome,
    session_contract::{EndpointRef, HistoryAvailability, SessionReadiness},
    session_read_wire::{DecimalPosition, SearchWords},
};
use agentstudio_test_support::{ReachTracker, campaign_settings};
use central_link_protocol::person_link_rpc::PersonSessionSummary;
use futures_util::FutureExt as _;
use hegel::{TestCase, generators as gs};
use std::{cell::RefCell, rc::Rc};
use tokio::sync::oneshot;

/// Three machines in scope. The last index is a machine no scope names.
const MACHINES: [&str; 4] = [
    "01938a3e-7c2d-7a11-8b22-334455667741",
    "01938a3e-7c2d-7a11-8b22-334455667742",
    "01938a3e-7c2d-7a11-8b22-334455667743",
    "01938a3e-7c2d-7a11-8b22-334455667744",
];

pub(super) fn machine_id(machine: usize) -> MachineId {
    MACHINES[machine].parse().unwrap()
}

pub(super) fn endpoint(machine: usize) -> EndpointRef {
    EndpointRef {
        service_id: format!("01900000-0000-7000-8000-00000000006{machine}"),
        endpoint_id: "claude-local".into(),
    }
}

/// The same session id on every machine: only the owner tells them apart.
pub(super) fn shared_session(machine: usize) -> SessionRef {
    SessionRef {
        endpoint: endpoint(machine),
        session_id: "shared".into(),
    }
}

pub(super) fn scope() -> GatewayScope {
    let machines = (0..3).map(|machine| {
        let scope = MachineScope {
            service_id: endpoint(machine).service_id,
            endpoints: ["claude-local".into()].into(),
        };
        (machine_id(machine), scope)
    });
    GatewayScope::multi_machine(machines.collect()).unwrap()
}

/// The addresses after Central listed the shared session on each of `machines`.
pub(super) fn listed_on(machines: &[usize]) -> ReplaceableLinkSessions {
    let addresses = ReplaceableLinkSessions::default();
    let routes = agentstudio_gateway_core::session::gateway_scope::SessionRoutes { scope: scope() };
    let summaries: Vec<PersonSessionSummary> = machines
        .iter()
        .map(|&machine| {
            serde_json::from_value(serde_json::json!({
                "centralSessionId": format!("01938a3e-7c2d-7a11-8b22-3344556677c{machine}"),
                "readAddress": { "machineId": MACHINES[machine], "sessionId": "shared" },
                "attachmentGeneration": 1,
                "workspaceId": "01938a3e-7c2d-7a11-8b22-334455667755",
                "agentProgram": "claude", "title": null, "sessionState": "active",
                "registeredAt": "2026-12-10T00:00:00.000Z", "settledAt": null,
            }))
            .unwrap()
        })
        .collect();
    assert!(routes.serves_machine(&machine_id(0)));
    addresses.replace_from_routed_machines(&routes, &summaries, true);
    addresses
}

/// How a link answers a switch that reached it.
#[derive(Clone, Copy, Debug, Default)]
enum SwitchAnswer {
    #[default]
    Accepts,
    Denied,
    Unavailable,
    /// It already took this newer switch.
    IsPast(u64),
}

/// One machine's link, recording what reached it.
#[derive(Default)]
struct RecordingLink {
    calls: Mutex<Vec<(&'static str, EndpointRef)>>,
    takes_structured_bodies: bool,
    switch_answer: Mutex<SwitchAnswer>,
    /// While set, the next switch answers only once the sender fires.
    held_switch: Mutex<Option<oneshot::Receiver<()>>>,
}

impl RecordingLink {
    fn record(&self, call: &'static str, endpoint: EndpointRef) {
        self.calls.lock().unwrap().push((call, endpoint));
    }
    fn taken(&self) -> Vec<(&'static str, EndpointRef)> {
        std::mem::take(&mut self.calls.lock().unwrap())
    }
}

impl SessionSource for RecordingLink {
    async fn local_activity(&self, target: SessionRef, _: CancellationToken) -> Activity {
        self.record("activity", target.endpoint);
        Activity::Running {
            turn_id: "remote".into(),
            waiting: Some(1),
        }
    }
    async fn inspect(
        &self,
        request: InspectArguments,
    ) -> Result<InspectResult, SessionSourceError> {
        self.record("inspect", request.target.endpoint.clone());
        Ok(InspectResult {
            target: request.target,
            readiness: SessionReadiness::SavedNotLoaded {
                history_id: "history".into(),
                saved_head: DecimalPosition(1),
            },
            history: HistoryAvailability::Available,
        })
    }
    async fn observe(
        &self,
        request: ObserveArguments,
        _: CancellationToken,
    ) -> Result<ObservationStream, SessionSourceError> {
        self.record("observe", request.target.endpoint);
        Ok(Box::pin(futures_util::stream::empty()))
    }
    async fn read_page(
        &self,
        request: SourcePageRequest,
        _: CancellationToken,
    ) -> Result<SourcePageOutcome, SourceReadError> {
        self.record("read page", request.target.endpoint);
        Ok(SourcePageOutcome::HitExpired)
    }
    async fn search(
        &self,
        request: SourceSearchRequest,
        _: CancellationToken,
    ) -> Result<SourceSearchResult, SourceReadError> {
        self.record("search", request.endpoint);
        Ok(SourceSearchResult {
            hits: Vec::new(),
            truncated: false,
        })
    }
    fn supports_structured_staging(&self) -> bool {
        self.takes_structured_bodies
    }
    async fn drive(&self, call: DrivingCall) -> Result<SessionCommandResult, SessionSourceError> {
        self.record("drive", call.target().endpoint.clone());
        Ok(SessionCommandResult {
            command_id: "command".into(),
            outcome: SessionCommandOutcome::InFlight,
            returned_text: None,
            router_reply: None,
        })
    }
    async fn switch_focus(
        &self,
        target: SessionRef,
        switch_number: u64,
    ) -> Result<SessionFocusResult, SessionSourceError> {
        self.record("switch focus", target.endpoint);
        let held = self.held_switch.lock().unwrap().take();
        if let Some(held) = held {
            held.await.unwrap();
        }
        match *self.switch_answer.lock().unwrap() {
            SwitchAnswer::Accepts => Ok(SessionFocusResult {
                accepted: true,
                current_switch_number: switch_number,
            }),
            SwitchAnswer::Denied => Err(SessionSourceError::Denied),
            SwitchAnswer::Unavailable => Err(SessionSourceError::Unavailable),
            SwitchAnswer::IsPast(current_switch_number) => Ok(SessionFocusResult {
                accepted: false,
                current_switch_number,
            }),
        }
    }
}

type Router = MultiMachineLinkRouter<RecordingLink>;

/// How a call ended, whatever it asked for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Ended {
    Answered,
    Denied,
    Unavailable,
}

fn ended<T>(outcome: Result<T, SourceReadError>) -> Ended {
    match outcome {
        Ok(_) => Ended::Answered,
        Err(SourceReadError::Source(SessionSourceError::Denied)) => Ended::Denied,
        Err(SourceReadError::Source(SessionSourceError::Unavailable)) => Ended::Unavailable,
        Err(SourceReadError::Source(SessionSourceError::RouterUnreachable)) => {
            panic!("no Router failure was reported")
        }
        Err(SourceReadError::Cancelled) => panic!("nothing was cancelled"),
    }
}

const CALLS: [&str; 5] = ["inspect", "observe", "read page", "search", "drive"];

/// Makes `call` for the shared session on `machine`. The links here answer at once, so a call
/// still pending is one that waited on some other machine.
fn call(router: &Router, call: &str, machine: usize) -> Ended {
    let target = shared_session(machine);
    let cancellation = CancellationToken::new();
    let outcome = async {
        match call {
            "inspect" => ended(
                router
                    .inspect(InspectArguments { target })
                    .await
                    .map_err(Into::into),
            ),
            "observe" => {
                let request = ObserveArguments {
                    target,
                    timeout_seconds: 1,
                    max_events: 1,
                    max_bytes: 1,
                    after_sequence: None,
                    epoch: None,
                };
                ended(
                    router
                        .observe(request, cancellation)
                        .await
                        .map_err(Into::into),
                )
            }
            "read page" => {
                let request = SourcePageRequest {
                    target,
                    selector: crate::session::session_source::SourcePageSelector::Newest,
                    item_limit: 1,
                    max_bytes: 1,
                };
                ended(router.read_page(request, cancellation).await)
            }
            "search" => {
                let request = SourceSearchRequest {
                    endpoint: target.endpoint,
                    words: SearchWords::try_from("words".to_owned()).unwrap(),
                    limit: 1,
                };
                ended(router.search(request, cancellation).await)
            }
            "drive" => {
                let status = DrivingCall::Status {
                    target,
                    command_id: "command".into(),
                };
                ended(router.drive(status).await.map_err(Into::into))
            }
            other => panic!("no such call: {other}"),
        }
    };
    outcome.now_or_never().expect("a call waited")
}

fn switch(router: &Router, machine: usize, number: u64) -> Result<SessionFocusResult, Ended> {
    router
        .switch_focus(shared_session(machine), number)
        .now_or_never()
        .expect("a switch waited")
        .map_err(|error| ended::<()>(Err(error.into())))
}

struct RouterMachine {
    router: Router,
    /// Each machine's link as installed now. Machine 2 is in scope and never listed.
    links: [Option<Arc<RecordingLink>>; 4],
    newest_switch: u64,
    /// The newest number a link was sent and did not accept.
    failed_after_sending: Option<u64>,
    marks: Rc<RefCell<Vec<&'static str>>>,
}

impl RouterMachine {
    fn mark(&self, label: &'static str) {
        self.marks.borrow_mut().push(label);
    }

    /// The call reached `machine` alone, or no machine at all.
    fn assert_reached(&self, machine: Option<usize>, call: &'static str) {
        for (index, link) in self.links.iter().enumerate() {
            let Some(link) = link else { continue };
            let expected = if machine == Some(index) {
                vec![(call, endpoint(index))]
            } else {
                Vec::new()
            };
            assert_eq!(link.taken(), expected, "machine {index}");
        }
    }
}

#[hegel::state_machine]
impl RouterMachine {
    #[rule]
    fn install(&mut self, tc: TestCase) {
        let machine = tc.draw(gs::integers::<usize>().max_value(1));
        let link = Arc::new(RecordingLink::default());
        self.router.install_link(machine_id(machine), link.clone());
        self.links[machine] = Some(link);
    }

    #[rule]
    fn withdraw(&mut self, tc: TestCase) {
        let machine = tc.draw(gs::integers::<usize>().max_value(1));
        self.router.withdraw_link(&machine_id(machine));
        self.links[machine] = None;
    }

    #[rule]
    fn ask(&mut self, tc: TestCase) {
        let machine = tc.draw(gs::integers::<usize>().max_value(3));
        let asked = CALLS[tc.draw(gs::integers::<usize>().max_value(CALLS.len() - 1))];
        let expected = match (machine, asked) {
            // In scope, so a search may name it, but no session of it was ever listed.
            (2, "search") => Ended::Unavailable,
            (2 | 3, _) => Ended::Denied,
            _ if self.links[machine].is_some() => Ended::Answered,
            _ => Ended::Unavailable,
        };

        assert_eq!(
            call(&self.router, asked, machine),
            expected,
            "{asked} on machine {machine}"
        );

        self.assert_reached((expected == Ended::Answered).then_some(machine), asked);
        self.mark(match expected {
            Ended::Answered if self.links[1 - machine].is_none() => {
                "answered while another is away"
            }
            Ended::Answered => "answered with every machine here",
            Ended::Denied => "denied",
            Ended::Unavailable => "unavailable",
        });
    }

    #[rule]
    fn switch_screen(&mut self, tc: TestCase) {
        let machine = tc.draw(gs::integers::<usize>().max_value(3));
        let late = tc.draw(gs::integers::<u64>().max_value(2));
        let number = (self.newest_switch + 1).saturating_sub(late);
        let answer = tc.draw(gs::sampled_from(vec![
            SwitchAnswer::Accepts,
            SwitchAnswer::Accepts,
            SwitchAnswer::Denied,
            SwitchAnswer::Unavailable,
            SwitchAnswer::IsPast(self.newest_switch + 5),
        ]));
        if let Some(link) = &self.links[machine] {
            *link.switch_answer.lock().unwrap() = answer;
        }

        let outcome = switch(&self.router, machine, number);

        let here = machine < 2 && self.links[machine].is_some();
        let newer = number > self.newest_switch;
        self.assert_reached((here && newer).then_some(machine), "switch focus");
        if !here {
            let expected = if machine < 2 {
                Ended::Unavailable
            } else {
                Ended::Denied
            };
            assert_eq!(outcome, Err(expected));
            self.mark("switch not sent and not counted");
            return;
        }
        if newer && !matches!(answer, SwitchAnswer::Accepts) {
            self.failed_after_sending = Some(number);
            let (expected, label) = match answer {
                SwitchAnswer::Denied => (Err(Ended::Denied), "switch denied after it was sent"),
                SwitchAnswer::Unavailable => (
                    Err(Ended::Unavailable),
                    "switch unavailable after it was sent",
                ),
                _ => (
                    Ok(SessionFocusResult {
                        accepted: false,
                        current_switch_number: self.newest_switch + 5,
                    }),
                    "switch refused by its machine",
                ),
            };
            assert_eq!(outcome, expected);
            self.mark(label);
            return;
        }
        if newer {
            self.newest_switch = number;
            if self.failed_after_sending.take() == Some(number) {
                self.mark("the number that failed after sending was accepted on a retry");
            }
        }
        assert_eq!(
            outcome,
            Ok(SessionFocusResult {
                accepted: newer,
                current_switch_number: self.newest_switch,
            })
        );
        self.mark(if newer {
            "newest switch taken"
        } else {
            "late switch refused"
        });
    }
}

#[test]
fn every_call_reaches_the_machine_that_owns_its_session_and_no_other() {
    let mut reach = ReachTracker::new(&[
        "answered while another is away",
        "answered with every machine here",
        "denied",
        "unavailable",
        "switch not sent and not counted",
        "newest switch taken",
        "late switch refused",
        "switch denied after it was sent",
        "switch unavailable after it was sent",
        "switch refused by its machine",
        "the number that failed after sending was accepted on a retry",
    ]);
    hegel::Hegel::new(|tc| {
        let marks = Rc::new(RefCell::new(Vec::new()));
        let machine = RouterMachine {
            router: MultiMachineLinkRouter::new(scope(), listed_on(&[0, 1])),
            links: Default::default(),
            newest_switch: 0,
            failed_after_sending: None,
            marks: marks.clone(),
        };
        hegel::stateful::machine(machine).steps(30).run(tc);
        for label in marks.borrow().iter() {
            reach.mark(label);
        }
    })
    .settings(campaign_settings("multi-machine routing", 500))
    .run();
    reach.assert_all_reached();
}

fn two_machines() -> (Router, [Arc<RecordingLink>; 2]) {
    let router = MultiMachineLinkRouter::new(scope(), listed_on(&[0, 1]));
    let links = [0, 1].map(|machine| {
        let link = Arc::new(RecordingLink::default());
        router.install_link(machine_id(machine), link.clone());
        link
    });
    (router, links)
}

#[tokio::test]
async fn activity_follows_the_owner_and_withdrawal_is_isolated() {
    let (router, [local, remote]) = two_machines();
    let read = |i| router.local_activity(shared_session(i), CancellationToken::new());
    let running = Activity::Running {
        turn_id: "remote".into(),
        waiting: Some(1),
    };
    assert_eq!(read(1).await, running);
    assert!(local.taken().is_empty());
    router.withdraw_link_if_same(&machine_id(1), &remote);
    assert_eq!(read(1).await, Activity::Unknown);
    assert_eq!(read(0).await, running);
    assert_eq!(remote.taken(), [("activity", endpoint(1))]);
    assert_eq!(local.taken(), [("activity", endpoint(0))]);
}
const fn switched(accepted: bool, current_switch_number: u64) -> SessionFocusResult {
    SessionFocusResult {
        accepted,
        current_switch_number,
    }
}

/// Machine 1's link takes the switch and fails: the screen is still on machine 0, and the
/// number is free for it.
#[test]
fn a_switch_that_failed_after_it_was_sent_leaves_its_number_to_another_machine() {
    for (answer, seen) in [
        (SwitchAnswer::Denied, Ended::Denied),
        (SwitchAnswer::Unavailable, Ended::Unavailable),
    ] {
        let (router, links) = two_machines();
        assert_eq!(switch(&router, 0, 1), Ok(switched(true, 1)));
        *links[1].switch_answer.lock().unwrap() = answer;

        assert_eq!(switch(&router, 1, 2), Err(seen));

        assert_eq!(links[1].taken(), [("switch focus", endpoint(1))]);
        assert_eq!(switch(&router, 0, 2), Ok(switched(true, 2)), "{answer:?}");
    }
}

#[test]
fn a_switch_answered_after_a_newer_one_was_accepted_is_late_and_rolls_nothing_back() {
    let (router, links) = two_machines();
    assert_eq!(switch(&router, 0, 1), Ok(switched(true, 1)));
    let (release, held) = oneshot::channel();
    *links[1].held_switch.lock().unwrap() = Some(held);
    let mut older = std::pin::pin!(router.switch_focus(shared_session(1), 2));
    assert!(older.as_mut().now_or_never().is_none());
    assert_eq!(links[1].taken(), [("switch focus", endpoint(1))]);
    assert_eq!(switch(&router, 0, 3), Ok(switched(true, 3)));

    release.send(()).unwrap();
    let older = older.now_or_never().expect("the switch was released");

    assert_eq!(older.unwrap(), switched(false, 3));
    assert_eq!(switch(&router, 0, 2), Ok(switched(false, 3)));
}

/// The screen moved from machine 0 to machine 1; machine 0 alone would take the late switch.
#[test]
fn a_late_switch_is_refused_even_by_a_machine_that_never_saw_the_newer_one() {
    let (router, links) = two_machines();
    assert!(switch(&router, 0, 1).unwrap().accepted);
    assert!(switch(&router, 1, 2).unwrap().accepted);
    links[0].taken();

    let late = switch(&router, 0, 2).unwrap();

    assert_eq!(
        late,
        SessionFocusResult {
            accepted: false,
            current_switch_number: 2,
        }
    );
    assert!(links[0].taken().is_empty());
}

/// Links to machine 1 that nobody serves by now neither take it away nor take it over.
#[test]
fn a_replaced_link_neither_withdraws_nor_displaces_its_successor() {
    let (router, [_, old]) = two_machines();
    let successor = Arc::new(RecordingLink::default());
    router.install_link(machine_id(1), successor.clone());

    router.withdraw_link_if_same(&machine_id(1), &old);
    router.install_link_if_vacant(machine_id(1), old.clone());
    assert_eq!(call(&router, "drive", 1), Ended::Answered);
    assert_eq!(successor.taken(), [("drive", endpoint(1))]);
    assert!(old.taken().is_empty());

    router.withdraw_link_if_same(&machine_id(1), &successor);
    assert_eq!(call(&router, "drive", 1), Ended::Unavailable);
    router.install_link_if_vacant(machine_id(1), old.clone());
    assert_eq!(call(&router, "drive", 1), Ended::Answered);
    assert_eq!(old.taken(), [("drive", endpoint(1))]);
}

#[test]
fn structured_bodies_are_offered_only_when_every_link_takes_them() {
    let router = MultiMachineLinkRouter::new(scope(), listed_on(&[0, 1]));
    let link = |takes_structured_bodies| {
        Arc::new(RecordingLink {
            takes_structured_bodies,
            ..RecordingLink::default()
        })
    };
    assert!(!router.supports_structured_staging());
    router.install_link(machine_id(0), link(true));
    assert!(router.supports_structured_staging());
    router.install_link(machine_id(1), link(false));
    assert!(!router.supports_structured_staging());
}
