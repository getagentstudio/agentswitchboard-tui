use crate::{
    SwitchboardTransport,
    approval_forms::{answer, describe},
    command_routes::PendingEffect,
    opencode_route_table::{json_response, refusal},
    opencode_transport::Reply,
};
use agentstudio_gateway_contract::local_approval_wire::{
    ApprovalDecideReply, GatewayApprovalAnswer, GatewayWaitingApproval,
};
use agstui_driving_core::{
    ApprovalListState, DecisionKey, DriveEffect, DriveEvent, run_with_budget,
};
use serde_json::{Value, json};
use std::sync::Arc;

impl SwitchboardTransport {
    pub(crate) async fn approvals(&self, form: bool) -> Reply {
        // A queued read belongs to the original focus, even across a detach and reopen.
        let revision = self.lock().focus_revision.clone();
        let _refresh = self.approval_refresh.lock().await;
        let mut data = Vec::new();
        let refresh = {
            let mut state = self.lock();
            if !Arc::ptr_eq(&revision, &state.focus_revision) {
                return Err(refusal(409, "session changed"));
            }
            state.focused.clone().map(|target| {
                state
                    .core
                    .apply(DriveEvent::RefreshApprovals { target })
                    .pop()
            })
        };
        if let Some(effect) = refresh {
            let Some(DriveEffect::ListApprovals {
                arguments,
                budget,
                generation,
            }) = effect
            else {
                return Err(refusal(409, "refresh rejected"));
            };
            let target = arguments.target.clone();
            let response = run_with_budget(
                self.clock.as_ref(),
                budget,
                self.backend.list_approvals(arguments),
            )
            .await;
            let event = match response {
                Ok(reply) => DriveEvent::ApprovalsAnswered {
                    target: target.clone(),
                    generation,
                    reply,
                },
                Err(err) => DriveEvent::ApprovalsCallFailed {
                    target: target.clone(),
                    generation,
                    cause: err.to_string(),
                },
            };
            self.update_screen(|state| {
                if !Arc::ptr_eq(&revision, &state.focus_revision)
                    || state.focused.as_ref() != Some(&target)
                {
                    return Err(refusal(409, "session changed"));
                }
                state.core.apply(event);
                let Some(ApprovalListState::Ready {
                    items,
                    generation: current,
                }) = state.core.approvals(&target).map(|s| &s.state)
                else {
                    return Err(refusal(502, "approvals unavailable"));
                };
                if *current != generation {
                    return Err(refusal(409, "superseded refresh"));
                }
                for item in items {
                    let (is_form, row) = describe(&target.session_id, item);
                    if is_form == form {
                        if form {
                            self.emit("form.created", json!({"form":row}))
                        } else {
                            self.emit("permission.asked", row.clone())
                        }
                        data.push(row);
                    }
                }
                Ok(())
            })?;
        }
        Ok(json_response(
            200,
            json!({"location":{"directory":"/"},"data":data}),
        ))
    }

    pub(crate) async fn decide(
        &self,
        session: &str,
        request: &str,
        form: bool,
        body: &[u8],
    ) -> Reply {
        let input: Value =
            serde_json::from_slice(body).map_err(|_| refusal(400, "invalid answer"))?;
        let effect = {
            let mut state = self.lock();
            let target = state
                .focused
                .clone()
                .filter(|t| t.session_id == session)
                .ok_or_else(|| refusal(409, "session changed"))?;
            if state
                .attachment
                .as_ref()
                .is_some_and(|a| a.projection.revoked())
            {
                return Err(refusal(403, "revoked"));
            }
            let Some(ApprovalListState::Ready { items, .. }) =
                state.core.approvals(&target).map(|s| &s.state)
            else {
                return Err(refusal(409, "refresh approvals"));
            };
            let item = items
                .iter()
                .find(|a| a.request_id() == request)
                .ok_or_else(|| refusal(404, "request not visible"))?;
            let answer =
                answer(item, form, &input).ok_or_else(|| refusal(400, "answer not offered"))?;
            let key = DecisionKey {
                target: target.clone(),
                request_id: request.into(),
            };
            let operation_id = match state.core.pending_decisions().get(&key) {
                Some(p) => p.operation_id.clone(),
                None => self.fresh_id()?,
            };
            let effect = state.core.apply(DriveEvent::SubmitDecision {
                target,
                request_id: request.into(),
                operation_id,
                answer,
            });
            effect.into_iter().next()
        };
        let reply = self.finish_decision(effect).await?;
        if !matches!(reply, ApprovalDecideReply::SavedDecision {}) {
            return Err(refusal(409, "decision not saved"));
        }
        if form {
            self.emit(
                "form.replied",
                json!({"id":request,"sessionID":session,"answer":input.get("answer")}),
            );
        } else {
            self.emit(
                "permission.replied",
                json!({"requestID":request,"sessionID":session,"reply":input.get("decision")}),
            );
        }
        Ok(json_response(204, Value::Null))
    }

    pub async fn submit_answer(
        &self,
        key: DecisionKey,
        answer: GatewayApprovalAnswer,
        retry: Option<String>,
    ) -> Option<ApprovalDecideReply> {
        let effect = {
            let mut state = self.lock();
            if state.focused.as_ref() != Some(&key.target)
                || state
                    .attachment
                    .as_ref()
                    .is_some_and(|a| a.projection.revoked())
            {
                return None;
            }
            let ApprovalListState::Ready { items, .. } = &state.core.approvals(&key.target)?.state
            else {
                return None;
            };
            let mut matching = items
                .iter()
                .filter(|item| item.request_id() == key.request_id);
            let offered = match (matching.next()?, &answer) {
                (
                    GatewayWaitingApproval::ProviderApproval { options, .. },
                    GatewayApprovalAnswer::Approval { option_id },
                ) => {
                    (1..=16).contains(option_id)
                        && options.iter().filter(|o| o.id == *option_id).count() == 1
                }
                (
                    GatewayWaitingApproval::ProviderQuestion { .. },
                    GatewayApprovalAnswer::Question { .. },
                ) => true,
                _ => false,
            };
            if !offered || matching.next().is_some() {
                return None;
            }
            let operation_id = match (state.core.pending_decisions().get(&key), retry) {
                (Some(p), Some(id)) if p.operation_id == id && p.answer == answer => id,
                (None, None) => self.fresh_id().ok()?,
                _ => return None,
            };
            state
                .core
                .apply(DriveEvent::SubmitDecision {
                    target: key.target,
                    request_id: key.request_id,
                    operation_id,
                    answer,
                })
                .pop()
        };
        self.finish_decision(effect).await.ok()
    }
    async fn finish_decision(
        &self,
        effect: Option<DriveEffect>,
    ) -> Result<ApprovalDecideReply, adapter_api::transport::Response> {
        let Some(DriveEffect::DecideApproval {
            arguments,
            attempt,
            budget,
        }) = effect
        else {
            return Err(refusal(409, "decision conflict"));
        };
        let request = arguments.request_id.clone();
        let target = arguments.target.clone();
        let operation_id = arguments.operation_id.clone();
        let mut pending = PendingEffect::new(
            self,
            DriveEvent::DecisionCallFailed {
                target: target.clone(),
                request_id: request.clone(),
                operation_id: operation_id.clone(),
                attempt,
                cause: "decision outcome unknown".into(),
            },
        );
        let reply = run_with_budget(
            self.clock.as_ref(),
            budget,
            self.backend.decide_approval(arguments),
        )
        .await
        .map_err(|_| refusal(502, "decision outcome unknown"))?;

        pending.finish(DriveEvent::DecisionAnswered {
            target,
            request_id: request,
            operation_id,
            attempt,
            reply: reply.clone(),
        });
        Ok(reply)
    }
}
