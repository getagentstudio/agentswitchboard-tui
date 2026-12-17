//! The Person-Link's approval calls against a loopback WebSocket speaking Central's frames: a
//! stand-in Central with one session, its waiting requests and Central's decide rules (first
//! answer wins, an operation id replays its saved result, another answer under it conflicts).
//! The stand-in is shared with the approval source's tests.

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};

use agentstudio_link_quiche::ManualLinkClock;
use approval_request_protocol::{ApprovalDecideReply, ApprovalListReply, ApprovalReadReply};
use central_link_protocol::person_link_rpc::{
    ListPersonSessionsRpc, PersonSessionCursor, PersonSessionPage,
};
use central_link_protocol::{CentralCall, LinkCallRefusal, TypedCallResult};
use fleet_rpc::Envelope;
use serde_json::{Value, json};

use super::*;
use crate::remote::central_person_link::LINK_SUBPROTOCOL;
use crate::remote::central_person_link::tests::{AfterReply, FakePersonCentral, MACHINE, bounded};

pub(crate) const CENTRAL_SESSION: &str = "01938a3e-7c2d-7a11-8b22-3344556677c1";
/// Another session the same person may see, on the same far Mac.
pub(crate) const OTHER_CENTRAL_SESSION: &str = "01938a3e-7c2d-7a11-8b22-3344556677c2";
const OTHER_MACHINE: &str = "01938a3e-7c2d-7a11-8b22-334455667742";
pub(crate) const PERSON: &str = "01938a3e-7c2d-7a11-8b22-334455667701";
pub(crate) const OTHER_PERSON: &str = "01938a3e-7c2d-7a11-8b22-334455667702";
pub(crate) const ONCE_ONLY: &str = "01938a3e-7c2d-7a11-8b22-3344556678a1";
pub(crate) const KEPT_SETTING: &str = "01938a3e-7c2d-7a11-8b22-3344556678a2";
pub(crate) const OPERATION_A: &str = "01938a3e-7c2d-7d11-8b22-3344556679a1";
pub(crate) const OPERATION_B: &str = "01938a3e-7c2d-7d11-8b22-3344556679a2";

/// What the stand-in Central holds.
#[derive(Default)]
pub(crate) struct CentralApprovals {
    pub waiting: Vec<Value>,
    /// Ended requests, still readable by their destinations (`approvals/R16`). The stand-in keeps
    /// the view it raised; only its session and offer are read back.
    pub ended: Vec<Value>,
    pub decided: HashMap<String, &'static str>,
    /// Requests that reached their deadline unanswered.
    pub timed_out: Vec<String>,
    pub operations: HashMap<String, (String, Value, Value)>,
    pub applied_decisions: usize,
    /// Every `decidePersonApproval` call that reached Central.
    pub decide_calls: usize,
    pub list_bodies: Vec<Value>,
    /// Pages of other machines' sessions listed before the page holding `s-forty`.
    pub session_pages_before: usize,
}

impl CentralApprovals {
    /// Another person's client answers `request_id` first.
    pub(crate) fn settle_elsewhere(&mut self, request_id: &str) {
        self.end(request_id);
        self.decided.insert(request_id.to_owned(), OTHER_PERSON);
        self.applied_decisions += 1;
    }

    /// `request_id` reaches its deadline with no answer (`approvals/R3`).
    pub(crate) fn time_out(&mut self, request_id: &str) {
        self.end(request_id);
        self.timed_out.push(request_id.to_owned());
    }

    /// Moves `request_id` from waiting to ended; false when it was not waiting.
    fn end(&mut self, request_id: &str) -> bool {
        let Some(position) = self
            .waiting
            .iter()
            .position(|view| view["requestId"] == request_id)
        else {
            return false;
        };
        let view = self.waiting.remove(position);
        self.ended.push(view);
        true
    }
}

/// A session of another Mac, filling page `page` of the person's session list.
fn other_machine_session(page: usize) -> Value {
    json!({
        "centralSessionId": format!("01938a3e-7c2d-7a11-8b22-33445566{page:04x}"),
        "readAddress": { "machineId": OTHER_MACHINE, "sessionId": format!("s-other-{page}") },
        "attachmentGeneration": 1,
        "workspaceId": "01938a3e-7c2d-7a11-8b22-334455667755",
        "agentProgram": "codex",
        "title": "elsewhere",
        "sessionState": "active",
        "registeredAt": "2026-12-10T00:00:00.000Z",
        "settledAt": null,
    })
}

/// Page `page` of the person's session list: other Macs' sessions until `s-forty`'s page.
fn session_page(state: &CentralApprovals, page: usize) -> Value {
    if page < state.session_pages_before {
        let filler = other_machine_session(page);
        let next = json!({
            "registeredAt": filler["registeredAt"],
            "centralSessionId": filler["centralSessionId"],
        });
        return json!({ "sessions": [filler], "next": next });
    }
    json!({
        "sessions": [{
            "centralSessionId": CENTRAL_SESSION,
            "readAddress": { "machineId": MACHINE, "sessionId": "s-forty" },
            "attachmentGeneration": 2,
            "workspaceId": "01938a3e-7c2d-7a11-8b22-334455667755",
            "agentProgram": "claude",
            "title": "parser fix",
            "sessionState": "active",
            "registeredAt": "2026-12-10T00:00:00.000Z",
            "settledAt": null,
        }],
        "next": null,
    })
}

/// The page after the one whose last session the cursor names.
fn page_after(after: Option<&PersonSessionCursor>) -> usize {
    after.map_or(0, |cursor| {
        let id = cursor.central_session_id.to_string();
        usize::from_str_radix(id.get(id.len() - 4..).unwrap(), 16).unwrap() + 1
    })
}

pub(crate) fn approval_view(request_id: &str, always_lasts: Value) -> Value {
    json!({
        "kind": "providerApproval",
        "requestId": request_id,
        "sessionId": CENTRAL_SESSION,
        "offer": {
            "title": "Run the tests", "description": null, "subject": "crates",
            "options": [
                { "id": 1, "label": "Allow once", "effect": "allow", "lasts": { "kind": "thisRequest" } },
                { "id": 2, "label": "Always allow", "effect": "allow", "lasts": always_lasts },
                { "id": 3, "label": "Reject", "effect": "decline", "lasts": { "kind": "thisRequest" } },
            ],
        },
        "state": { "kind": "waiting", "status": "pending" },
        "window": { "raisedAt": "2026-12-11T10:00:00Z", "deadline": "2026-12-11T11:00:00Z" },
    })
}

/// Two waiting approvals: one whose lasting option is not verified, one kept in settings.
pub(crate) fn two_waiting() -> Arc<StdMutex<CentralApprovals>> {
    Arc::new(StdMutex::new(CentralApprovals {
        waiting: vec![
            approval_view(ONCE_ONLY, json!({ "kind": "notVerified" })),
            approval_view(
                KEPT_SETTING,
                json!({ "kind": "keptUntilChanged", "kept": "agentSettingsFile" }),
            ),
        ],
        ..CentralApprovals::default()
    }))
}

fn decide_reply(state: &mut CentralApprovals, request_id: &str, answer: Value) -> Value {
    if let Some(by) = state.decided.get(request_id) {
        return json!({ "kind": "alreadyDecided", "by": { "kind": "person", "personId": by }, "at": "2026-12-11T10:05:00Z" });
    }
    if state.timed_out.iter().any(|ended| ended == request_id) {
        return json!({ "kind": "tooLate" });
    }
    if !state.end(request_id) {
        return json!({ "kind": "notVisible" });
    }
    state.decided.insert(request_id.to_owned(), PERSON);
    state.applied_decisions += 1;
    json!({ "kind": "savedDecision", "decision": { "by": { "kind": "person", "personId": PERSON }, "answer": answer } })
}

/// Central's answers over the stand-in's state.
pub(crate) fn central_answers(
    state: Arc<StdMutex<CentralApprovals>>,
) -> crate::remote::central_person_link::tests::Answer {
    Arc::new(move |call: &CentralCall| {
        let mut state = state.lock().unwrap();
        let reply = match call {
            CentralCall::ListPersonSessions(envelope) => {
                let page_number = page_after(envelope.body.after.as_ref());
                let page: PersonSessionPage =
                    serde_json::from_value(session_page(&state, page_number)).unwrap();
                ListPersonSessionsRpc::reply(Envelope {
                    target: envelope.target.clone(),
                    body: page,
                })
            }
            CentralCall::ListPersonApprovals(envelope) => {
                state
                    .list_bodies
                    .push(serde_json::to_value(&envelope.body).unwrap());
                let items: Vec<Value> = state
                    .waiting
                    .iter()
                    .filter(|view| {
                        envelope.body.session_id.as_ref().map(ToString::to_string)
                            == view["sessionId"].as_str().map(str::to_owned)
                    })
                    .map(|view| {
                        json!({
                            "requestId": view["requestId"], "sessionId": view["sessionId"],
                            "kind": view["kind"], "state": { "kind": "waiting" },
                            "raisedAt": "2026-12-11T10:00:00Z", "deadline": "2026-12-11T11:00:00Z",
                        })
                    })
                    .collect();
                let body: ApprovalListReply =
                    serde_json::from_value(json!({ "kind": "page", "items": items, "next": null }))
                        .unwrap();
                ListPersonApprovalsRpc::reply(Envelope {
                    target: envelope.target.clone(),
                    body,
                })
            }
            CentralCall::ReadPersonApproval(envelope) => {
                let wanted = envelope.body.request_id.to_string();
                let body: ApprovalReadReply = match state
                    .waiting
                    .iter()
                    .chain(state.ended.iter())
                    .find(|view| view["requestId"] == wanted.as_str())
                {
                    Some(view) => {
                        serde_json::from_value(json!({ "kind": "request", "view": view })).unwrap()
                    }
                    None => serde_json::from_value(json!({ "kind": "notVisible" })).unwrap(),
                };
                ReadPersonApprovalRpc::reply(Envelope {
                    target: envelope.target.clone(),
                    body: Box::new(body),
                })
            }
            CentralCall::DecidePersonApproval(envelope) => {
                state.decide_calls += 1;
                let request_id = envelope.body.request_id.to_string();
                let operation = envelope.body.operation_id.to_string();
                let answer = serde_json::to_value(&envelope.body.answer).unwrap();
                let reply = match state.operations.get(&operation) {
                    Some((saved_request, saved_answer, saved))
                        if *saved_request == request_id && *saved_answer == answer =>
                    {
                        saved.clone()
                    }
                    Some(_) => json!({ "kind": "operationConflict" }),
                    None => {
                        let reply = decide_reply(&mut state, &request_id, answer.clone());
                        state
                            .operations
                            .insert(operation, (request_id, answer, reply.clone()));
                        reply
                    }
                };
                DecidePersonApprovalRpc::reply(Envelope {
                    target: envelope.target.clone(),
                    body: serde_json::from_value::<ApprovalDecideReply>(reply).unwrap(),
                })
            }
            _ => {
                return TypedCallResult::Refused {
                    reason: LinkCallRefusal::UnknownCall,
                };
            }
        };
        TypedCallResult::Answered { reply }
    })
}

pub(crate) async fn stand_in_central(state: Arc<StdMutex<CentralApprovals>>) -> FakePersonCentral {
    FakePersonCentral::start(
        central_answers(state),
        Some(LINK_SUBPROTOCOL),
        AfterReply::KeepOpen,
    )
    .await
}

pub(crate) fn person_client(central: &FakePersonCentral) -> CentralPersonLinkClient {
    CentralPersonLinkClient::new(
        central.settings(),
        Arc::new(ManualLinkClock::at_unix_ms(1_796_691_000_000)),
    )
}

#[tokio::test]
async fn list_read_and_decide_round_trip_as_central_frames() {
    // Arrange
    let state = two_waiting();
    let central = stand_in_central(state.clone()).await;
    let client = person_client(&central);
    let session: CentralSessionId = CENTRAL_SESSION.parse().unwrap();

    // Act
    let listed = bounded(
        "list",
        client.list_person_approvals(ApprovalListFilter::Waiting, None, Some(session)),
    )
    .await
    .unwrap();
    let read = bounded(
        "read",
        client.read_person_approval(ONCE_ONLY.parse().unwrap()),
    )
    .await
    .unwrap();
    let decided = bounded(
        "decide",
        client.decide_person_approval(
            ONCE_ONLY.parse().unwrap(),
            OPERATION_A.parse().unwrap(),
            Answer::Approval {
                option_id: approval_request_protocol::OfferedOptionId::new(1).unwrap(),
            },
        ),
    )
    .await
    .unwrap();

    // Assert: the list names the waiting filter and the session; the read is the full view;
    // the decide is saved as this person.
    let ApprovalListReply::Page { items, next } = listed;
    assert_eq!(items.len(), 2);
    assert_eq!(next, None);
    assert_eq!(
        state.lock().unwrap().list_bodies,
        vec![json!({ "filter": "waiting", "sessionId": CENTRAL_SESSION })]
    );
    let ApprovalReadReply::Request { view } = read else {
        panic!("not visible");
    };
    assert_eq!(
        view.provider_approval_offer().unwrap().title.as_str(),
        "Run the tests"
    );
    assert!(matches!(decided, ApprovalDecideReply::SavedDecision { .. }));
    assert_eq!(state.lock().unwrap().applied_decisions, 1);
}

#[tokio::test]
async fn a_replayed_operation_returns_its_saved_result_and_refusals_are_typed() {
    // Arrange
    let state = two_waiting();
    let central = stand_in_central(state.clone()).await;
    let client = person_client(&central);
    let allow = |option| Answer::Approval {
        option_id: approval_request_protocol::OfferedOptionId::new(option).unwrap(),
    };
    let decide = |request: &str, operation: &str, option| {
        client.decide_person_approval(
            request.parse().unwrap(),
            operation.parse().unwrap(),
            allow(option),
        )
    };

    // Act
    let first = bounded("first", decide(ONCE_ONLY, OPERATION_A, 1))
        .await
        .unwrap();
    let replay = bounded("replay", decide(ONCE_ONLY, OPERATION_A, 1))
        .await
        .unwrap();
    let conflict = bounded("conflict", decide(ONCE_ONLY, OPERATION_A, 3))
        .await
        .unwrap();
    state.lock().unwrap().settle_elsewhere(KEPT_SETTING);
    let late = bounded("late", decide(KEPT_SETTING, OPERATION_B, 1))
        .await
        .unwrap();
    // A request this person was never a destination of.
    let hidden = bounded(
        "hidden",
        client.read_person_approval("01938a3e-7c2d-7a11-8b22-3344556678ff".parse().unwrap()),
    )
    .await
    .unwrap();

    // Assert: one decision for the replayed operation, each refusal its own kind.
    assert_eq!(first, replay);
    assert!(matches!(
        conflict,
        ApprovalDecideReply::OperationConflict {}
    ));
    assert!(matches!(late, ApprovalDecideReply::AlreadyDecided { .. }));
    assert!(matches!(hidden, ApprovalReadReply::NotVisible {}));
    assert_eq!(state.lock().unwrap().applied_decisions, 2);
}

#[tokio::test]
async fn an_answer_after_the_deadline_is_too_late_and_decides_nothing() {
    // Arrange: one request times out before this person answers it.
    let state = two_waiting();
    let central = stand_in_central(state.clone()).await;
    let client = person_client(&central);
    state.lock().unwrap().time_out(ONCE_ONLY);

    // Act
    let late = bounded(
        "too late",
        client.decide_person_approval(
            ONCE_ONLY.parse().unwrap(),
            OPERATION_A.parse().unwrap(),
            Answer::Approval {
                option_id: approval_request_protocol::OfferedOptionId::new(1).unwrap(),
            },
        ),
    )
    .await
    .unwrap();

    // Assert: Central's own TooLate reaches the gateway typed, and the screen's reason says so.
    assert_eq!(late, ApprovalDecideReply::TooLate {});
    assert!(matches!(
        crate::approvals::approval_wire_mapping::screen_decide_reply(&late),
        agentstudio_gateway_contract::local_approval_wire::ApprovalDecideReply::TooLate { ref reason }
            if reason.starts_with("Too late")
    ));
    assert_eq!(state.lock().unwrap().applied_decisions, 0);
}

#[tokio::test]
async fn an_unreachable_central_is_an_error_never_an_empty_list() {
    // Arrange: a Central whose port was bound and closed again, so nothing listens on it.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = closed.local_addr().unwrap();
    drop(closed);
    let settings = crate::remote::person_link_settings::PersonLinkSettings {
        url: crate::remote::person_link_settings::PersonLinkUrl::parse(&format!(
            "ws://{address}/v1/organizations/{}/ws/cli",
            crate::remote::central_person_link::tests::ORG
        ))
        .unwrap(),
        bearer: crate::remote::person_link_settings::PersonBearerToken::parse(
            crate::remote::central_person_link::tests::BEARER,
        )
        .unwrap(),
    };
    let client = CentralPersonLinkClient::new(
        settings,
        Arc::new(ManualLinkClock::at_unix_ms(1_796_691_000_000)),
    );

    // Act
    let listed = bounded(
        "unreachable",
        client.list_person_approvals(ApprovalListFilter::Waiting, None, None),
    )
    .await;

    // Assert
    assert_eq!(listed.unwrap_err(), PersonLinkError::Unreachable);
}
