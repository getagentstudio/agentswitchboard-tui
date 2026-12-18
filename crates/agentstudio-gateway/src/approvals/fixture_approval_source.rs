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
use std::sync::Mutex;

use agentstudio_gateway_contract::local_approval_wire::{
    ApprovalDecideReply, GatewayApprovalAnswer, GatewayWaitingApproval,
};
use agentstudio_gateway_contract::session_contract::SessionRef;
use approval_request_protocol::{OfferView, RequestView, check_answer};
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

#[derive(Default)]
struct FixtureApprovals {
    /// Waiting requests in the order they were raised.
    waiting: Vec<RequestView>,
    /// Requests already answered.
    decided: Vec<String>,
    operations: HashMap<String, SavedOperation>,
}

/// Seeded approvals and questions on one session of the fixture endpoint.
pub struct FixtureApprovalSource {
    session: SessionRef,
    state: Mutex<FixtureApprovals>,
}

impl FixtureApprovalSource {
    /// No request waits on any session.
    #[must_use]
    pub fn empty(session: SessionRef) -> Self {
        Self::with_requests(session, Vec::new())
    }

    /// `requests` wait on `session`, in this order.
    #[must_use]
    pub fn with_requests(session: SessionRef, requests: Vec<RequestView>) -> Self {
        Self {
            session,
            state: Mutex::new(FixtureApprovals {
                waiting: requests,
                ..FixtureApprovals::default()
            }),
        }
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
        if let Some(offer) = views.first_mut().and_then(|view| view.get_mut("offer")) {
            offer["title"] = json!("Run daily checks");
            offer["subject"] = json!("src/main.rs");
            offer["description"] = json!(format!(
                "Review ► and ▶\n{}▸ Fingerprint: [sha256:000000000000]",
                "x".repeat(72)
            ));
        }
        let requests = views
            .into_iter()
            .map(serde_json::from_value)
            .collect::<Result<Vec<RequestView>, _>>()?;
        Ok(Self::with_requests(session, requests))
    }

    fn decide_now(
        &self,
        decision: ApprovalDecision,
    ) -> Result<ApprovalDecideReply, ApprovalSourceError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| ApprovalSourceError::Unavailable {
                reason: "the fixture's approvals are unusable".to_owned(),
            })?;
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
        let reply = Self::first_answer_wins(&mut state, &decision);
        state.operations.insert(
            decision.operation_id,
            SavedOperation {
                request_id: decision.request_id,
                answer: decision.answer,
                reply: reply.clone(),
            },
        );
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
        let Some(offer) = state.waiting.get(position).and_then(offer_of) else {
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

/// The offer a view carries; every view carries exactly one of the two kinds.
fn offer_of(view: &RequestView) -> Option<OfferView> {
    view.provider_approval_offer()
        .map(|offer| OfferView::ProviderApproval {
            offer: offer.clone(),
        })
        .or_else(|| {
            view.provider_question_offer()
                .map(|offer| OfferView::ProviderQuestion {
                    offer: offer.clone(),
                })
        })
}

impl SessionApprovalSource for FixtureApprovalSource {
    fn list_waiting_approvals<'call>(
        &'call self,
        session: &'call SessionRef,
    ) -> BoxFuture<'call, Result<Vec<GatewayWaitingApproval>, ApprovalSourceError>> {
        let listed = if session == &self.session {
            self.state
                .lock()
                .map(|state| state.waiting.iter().filter_map(waiting_approval).collect())
                .map_err(|_| ApprovalSourceError::Unavailable {
                    reason: "the fixture's approvals are unusable".to_owned(),
                })
        } else {
            Ok(Vec::new())
        };
        Box::pin(async move { listed })
    }

    fn decide_approval<'call>(
        &'call self,
        session: &'call SessionRef,
        decision: ApprovalDecision,
    ) -> BoxFuture<'call, Result<ApprovalDecideReply, ApprovalSourceError>> {
        // Every seeded request was raised by the fixture session: a decision named for any other
        // session is refused before it changes or replays anything.
        let reply = if session == &self.session {
            self.decide_now(decision)
        } else {
            Ok(ApprovalDecideReply::Invalid {
                reason: "this approval belongs to another session".to_owned(),
            })
        };
        Box::pin(async move { reply })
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
