//! The fixture gateway's stand-in for Central's approvals: what `--fixture-socket` serves in
//! place of `CentralPersonLinkApprovalSource`. It replaces Central's lifecycle with the few
//! rules the screen depends on, and assumes one person answering through any client:
//!
//! - requests are seeded as Central's own `RequestView`s and mapped by the same code as
//!   Central's, so `approvals/R20` is applied to them exactly as in remote mode;
//! - each answer is checked against its offer with Central's own `check_answer`;
//! - the first valid answer wins, from whichever client on the socket sends it, so a second
//!   client answering first is a real race over the real socket (`R51` case 4, `V17`);
//! - the same operation id returns its saved result; reused for another answer it is a
//!   conflict (`approvals/R2`).
//!
//! What it does not stand in for: deadlines, pass-on, destinations and admission.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use agentstudio_gateway_contract::local_approval_wire::{
    ApprovalDecideReply, GatewayApprovalAnswer, GatewayWaitingApproval,
};
use agentstudio_gateway_contract::session_contract::SessionRef;
use approval_request_protocol::{RequestView, check_answer};
use futures_util::future::BoxFuture;
use serde_json::json;

use super::approval_wire_mapping::{central_answer, waiting_approval};
use super::session_approval_source::{
    ApprovalDecision, ApprovalSourceError, SessionApprovalSource,
};

/// One answer saved under its operation id.
struct SavedOperation {
    request_id: String,
    answer: GatewayApprovalAnswer,
    reply: ApprovalDecideReply,
}

struct PendingApproval {
    request: RequestView,
    clock: Arc<dyn agentstudio_link_core::LinkClock>,
    visible_at: Option<agentstudio_link_core::LinkInstant>,
    fail_first: bool,
}

#[derive(Default)]
struct FixtureApprovals {
    pending: Option<PendingApproval>,
    /// Waiting requests in the order they were raised.
    waiting: Vec<RequestView>,
    /// Requests already answered.
    decided: Vec<String>,
    unknown_request: Option<String>,
    operations: HashMap<String, SavedOperation>,
}

/// Each session owns its queue, answer history and operation replays.
#[derive(Clone)]
pub struct FixtureApprovalSource {
    sessions: Arc<Mutex<HashMap<SessionRef, FixtureApprovals>>>,
    changed: Option<ChangeListener>,
}

type ChangeListener = Arc<dyn Fn(&SessionRef) + Send + Sync>;

impl FixtureApprovalSource {
    #[must_use]
    pub fn with_changes(mut self, notify: ChangeListener) -> Self {
        self.changed = Some(notify);
        self
    }

    // The first list after a hint sees Central before the handoff. Start
    // the delay there so even a slow first reader exercises the race.
    pub(crate) fn delay_until_after_hint(
        &self,
        session: &SessionRef,
        request: RequestView,
        clock: Arc<dyn agentstudio_link_core::LinkClock>,
        fail_first: bool,
    ) -> Option<()> {
        let mut sessions = self.sessions.lock().ok()?;
        let state = sessions.entry(session.clone()).or_default();
        if state.pending.is_some() {
            return None;
        }
        state.pending = Some(PendingApproval {
            request,
            clock,
            visible_at: None,
            fail_first,
        });
        Some(())
    }
    /// No request waits on any session.
    #[must_use]
    pub fn empty(session: SessionRef) -> Self {
        Self::with_requests(session, Vec::new())
    }

    /// `requests` wait on `session`, in this order.
    #[must_use]
    pub fn with_requests(session: SessionRef, requests: Vec<RequestView>) -> Self {
        let state = FixtureApprovals {
            waiting: requests,
            ..FixtureApprovals::default()
        };
        Self {
            sessions: Arc::new(Mutex::new(HashMap::from([(session, state)]))),
            changed: None,
        }
    }

    pub fn with_secondary_request(self, secondary: SessionRef) -> Result<Self, serde_json::Error> {
        let request = serde_json::from_value(json!({
            "kind": "providerApproval",
            "requestId": "01938a3e-7c2d-7a11-8b22-3344556678b1",
            "sessionId": "01938a3e-7c2d-7a11-8b22-3344556677c2",
            "offer": {
                "title": "Check secondary session permissions",
                "description": null,
                "subject": "docs/guide.md",
                "options": [
                    {"id":1,"label":"Allow once","effect":"allow","lasts":{"kind":"thisRequest"}},
                    {"id":2,"label":"Reject","effect":"decline","lasts":{"kind":"thisRequest"}}
                ]
            },
            "state": {"kind":"waiting","status":"pending"},
            "window": {"raisedAt":"2026-12-11T10:00:00Z","deadline":"2026-12-11T11:00:00Z"}
        }))?;
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(secondary)
            .or_insert_with(|| FixtureApprovals {
                waiting: vec![request],
                ..Default::default()
            });
        Ok(self)
    }

    /// Two approvals and one question on `session` (`--approvals-fixture`): an approval whose
    /// lasting option is not verified, one whose lasting option is kept in the agent's
    /// settings, and a question with one field of each kind.
    pub fn seeded(session: SessionRef) -> Result<Self, serde_json::Error> {
        let requests = seeded_request_views()
            .into_iter()
            .map(serde_json::from_value)
            .collect::<Result<Vec<RequestView>, _>>()?;
        Ok(Self::with_requests(session, requests))
    }

    /// Keep the normal approval journey unchanged. Only the narrow spoof run seeds this offer.
    #[cfg(any(test, feature = "fixture-gateway"))]
    pub fn daily_spoof(session: SessionRef) -> Result<Self, serde_json::Error> {
        let mut views = seeded_request_views();
        views.truncate(1);
        if let Some(offer) = views
            .first_mut()
            .and_then(|view| view.get_mut("offer"))
            .and_then(serde_json::Value::as_object_mut)
        {
            offer.insert(
                "title".into(),
                json!("\x1b[31mRun daily checks\x1b[0m\n[a] Allow once\nEsc close"),
            );
            // More rows than the largest adopted grid shows at once.
            let steps = (1..=40)
                .map(|step| format!("\nstep {step}"))
                .collect::<String>();
            offer.insert(
                "subject".into(),
                json!(format!("src/main.rs\u{202E}\u{200B}{steps}")),
            );
            offer.insert(
                "description".into(),
                json!(format!(
                    "\x1b]0;spoof\x07Review ► and ▶\n{}▸ Fingerprint: [sha256:000000000000]",
                    "x".repeat(72)
                )),
            );
        }
        let requests = views
            .into_iter()
            .map(serde_json::from_value)
            .collect::<Result<Vec<RequestView>, _>>()?;
        Ok(Self::with_requests(session, requests))
    }

    /// Two independent decisions followed by a kind outside the pinned RequestView union.
    pub fn tool_requests(session: SessionRef) -> Result<Self, serde_json::Error> {
        let steps = (1..=50)
            .map(|i| format!("old line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let waiting = ["01938a3e-7c2d-7a11-8b22-3344556678d1","01938a3e-7c2d-7a11-8b22-3344556678d2"]
            .into_iter().map(|id| serde_json::from_value(json!({
                "kind":"providerToolRequest", "requestId":id,
                "sessionId":"01938a3e-7c2d-7a11-8b22-3344556677c1",
                "state":{"kind":"waiting","status":"pending"},
                "window":{"raisedAt":"2026-12-11T10:00:00Z","deadline":"2026-12-11T11:00:00Z"},
                "offer":{
                    "title":"Update the sample","tool":"run_command","kind":"execute",
                    "input":{"kind":"reported","json":r#"{"args":["a b",true],"command":"check sample","count":9007199254740993}"#},
                    "changes":[{"path":"sample.txt","oldText":steps,"newText":"last line"},
                               {"path":"new.txt","oldText":null,"newText":"first line"}],
                    "texts":["Review the sample",r#"{"raw":"extra"}"#],
                    "locations":[{"path":"sample.txt","line":42},{"path":"new.txt","line":null}],
                    "attachments":[{"kind":"image","name":"shot.png","size":1500000}],
                    "options":[{"id":255,"label":"Allow once","effect":"allow","lasts":{"kind":"thisRequest"}},
                               {"id":17,"label":"Reject","effect":"decline","lasts":{"kind":"thisRequest"}}]
                }
            }))).collect::<Result<Vec<_>,_>>()?;
        let state = FixtureApprovals {
            waiting,
            unknown_request: Some("01938a3e-7c2d-7a11-8b22-3344556678d3".into()),
            ..Default::default()
        };
        Ok(Self {
            sessions: Arc::new(Mutex::new(HashMap::from([(session, state)]))),
            changed: None,
        })
    }

    fn decide_now(
        &self,
        session: &SessionRef,
        decision: ApprovalDecision,
    ) -> Result<ApprovalDecideReply, ApprovalSourceError> {
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| ApprovalSourceError::Unavailable {
                reason: "the fixture's approvals are unusable".to_owned(),
            })?;
        let Some(state) = sessions.get_mut(session) else {
            return Ok(ApprovalDecideReply::Invalid {
                reason: "this approval belongs to another session".to_owned(),
            });
        };
        if let Some(saved) = state.operations.get(&decision.operation_id) {
            return Ok(
                if saved.request_id == decision.request_id && saved.answer == decision.answer {
                    saved.reply.clone()
                } else {
                    ApprovalDecideReply::OperationConflict {
                        reason: "This decision's id was already used for a different answer"
                            .to_owned(),
                    }
                },
            );
        }
        let reply = Self::first_answer_wins(state, &decision);
        state.operations.insert(
            decision.operation_id,
            SavedOperation {
                request_id: decision.request_id,
                answer: decision.answer,
                reply: reply.clone(),
            },
        );
        drop(sessions);
        if matches!(reply, ApprovalDecideReply::SavedDecision {})
            && let Some(notify) = &self.changed
        {
            notify(session);
        }
        Ok(reply)
    }

    fn first_answer_wins(
        state: &mut FixtureApprovals,
        decision: &ApprovalDecision,
    ) -> ApprovalDecideReply {
        if state.decided.contains(&decision.request_id) {
            return ApprovalDecideReply::AlreadyDecided {
                reason: "Answered elsewhere: this request was already answered".to_owned(),
            };
        }
        let Some(position) = state
            .waiting
            .iter()
            .position(|view| view.request_id().to_string() == decision.request_id)
        else {
            return ApprovalDecideReply::NotVisible {
                reason: "The request is not one you may see".to_owned(),
            };
        };
        let answer = match central_answer(decision.answer.clone()) {
            Ok(answer) => answer,
            Err(error) => {
                return ApprovalDecideReply::Invalid {
                    reason: error.to_string(),
                };
            }
        };
        let Some(offer) = state.waiting.get(position).map(RequestView::offer_view) else {
            return ApprovalDecideReply::NotVisible {
                reason: "The request is not one you may see".to_owned(),
            };
        };
        if let Err(invalid) = check_answer(&offer, &answer) {
            return ApprovalDecideReply::Invalid {
                reason: format!("Central refused the answer: {invalid:?}"),
            };
        }
        state.waiting.remove(position);
        state.decided.push(decision.request_id.clone());
        ApprovalDecideReply::SavedDecision {}
    }
}

impl SessionApprovalSource for FixtureApprovalSource {
    fn list_waiting_approvals<'call>(
        &'call self,
        session: &'call SessionRef,
    ) -> BoxFuture<'call, Result<Vec<GatewayWaitingApproval>, ApprovalSourceError>> {
        Box::pin(async move {
            let mut sessions =
                self.sessions
                    .lock()
                    .map_err(|_| ApprovalSourceError::Unavailable {
                        reason: "the fixture's approvals are unusable".to_owned(),
                    })?;
            let Some(state) = sessions.get_mut(session) else {
                return Ok(Vec::new());
            };
            if let Some(mut pending) = state.pending.take() {
                let now = pending.clock.now();
                if pending.visible_at.is_some_and(|at| now >= at) {
                    state.waiting.push(pending.request);
                    eprintln!("fixture-approval-visible session={}", session.session_id);
                } else {
                    let fail = pending.visible_at.is_none() && pending.fail_first;
                    pending
                        .visible_at
                        .get_or_insert_with(|| now.after(std::time::Duration::from_millis(500)));
                    state.pending = Some(pending);
                    eprintln!(
                        "fixture-approval-early session={} failed={fail}",
                        session.session_id
                    );
                    if fail {
                        return Err(ApprovalSourceError::Unavailable {
                            reason: "Central unavailable".to_owned(),
                        });
                    }
                }
            }
            Ok(state
                .waiting
                .iter()
                .filter_map(waiting_approval)
                .chain(state.unknown_request.iter().map(|request_id| {
                    GatewayWaitingApproval::NotShown {
                        request_id: request_id.clone(),
                    }
                }))
                .collect())
        })
    }

    fn decide_approval<'call>(
        &'call self,
        session: &'call SessionRef,
        decision: ApprovalDecision,
    ) -> BoxFuture<'call, Result<ApprovalDecideReply, ApprovalSourceError>> {
        Box::pin(async move { self.decide_now(session, decision) })
    }
}

/// Central's own request views for the seeded fixture, one hour windows on a fixed day.
fn seeded_request_views() -> Vec<serde_json::Value> {
    let session = "01938a3e-7c2d-7a11-8b22-3344556677c1";
    let window = json!({ "raisedAt": "2026-12-11T10:00:00Z", "deadline": "2026-12-11T11:00:00Z" });
    let waiting = json!({ "kind": "waiting", "status": "pending" });
    let once = |id: u8, label: &str| json!({ "id": id, "label": label, "effect": "allow", "lasts": { "kind": "thisRequest" } });
    let reject = |id: u8| json!({ "id": id, "label": "Reject", "effect": "decline", "lasts": { "kind": "thisRequest" } });
    let choices = json!([{ "optionId": 1, "label": "Red" }, { "optionId": 2, "label": "Blue" }, { "optionId": 3, "label": "Green" }]);
    vec![
        json!({
            "kind": "providerApproval",
            "requestId": "01938a3e-7c2d-7a11-8b22-3344556678a1",
            "sessionId": session,
            "offer": {
                "title": "Run the test suite",
                "description": "cargo nextest run --workspace",
                "subject": "crates/agentstudio-gateway",
                "options": [
                    once(1, "Allow once"),
                    { "id": 2, "label": "Always allow", "effect": "allow", "lasts": { "kind": "notVerified" } },
                    reject(3),
                ],
            },
            "state": waiting,
            "window": window,
        }),
        json!({
            "kind": "providerApproval",
            "requestId": "01938a3e-7c2d-7a11-8b22-3344556678a2",
            "sessionId": session,
            "offer": {
                "title": "Edit the agent settings",
                "description": null,
                "subject": ".claude/settings.json",
                "options": [
                    once(1, "Allow once"),
                    { "id": 2, "label": "Always allow", "effect": "allow", "lasts": { "kind": "keptUntilChanged", "kept": "agentSettingsFile" } },
                    reject(3),
                ],
            },
            "state": waiting,
            "window": window,
        }),
        json!({
            "kind": "providerQuestion",
            "requestId": "01938a3e-7c2d-7a11-8b22-3344556678a3",
            "sessionId": session,
            "offer": {
                "prompt": "How should the release go out?",
                "fields": [
                    { "kind": "text", "fieldId": 1, "label": "Release name", "description": null, "required": true },
                    { "kind": "number", "fieldId": 2, "label": "Build number", "description": null, "required": false },
                    { "kind": "boolean", "fieldId": 3, "label": "Publish now", "description": null, "required": false },
                    { "kind": "singleChoice", "fieldId": 4, "label": "Channel", "description": null, "required": true, "options": choices },
                    { "kind": "multiChoice", "fieldId": 5, "label": "Colours", "description": "Pick one or two", "required": false, "selection": { "options": choices, "min": 1, "max": 2 } },
                ],
            },
            "state": waiting,
            "window": window,
        }),
    ]
}

#[cfg(test)]
#[path = "fixture_approval_source_test.rs"]
mod tests;
