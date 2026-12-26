use crate::{
    SwitchboardTransport, UNREPORTED_FOLDER,
    approval_forms::{answer, describe},
    command_routes::PendingEffect,
    opencode_route_table::{json_response, refusal},
    opencode_transport::{Reply, Screen},
};
use adapter_api::generated::{
    FormCancelledData, FormRepliedData, PermissionRepliedData, PermissionReply,
};
use agentstudio_gateway_contract::local_approval_wire::{
    ApprovalDecideReply, GatewayApprovalAnswer, GatewayOptionEffect, GatewayQuestionAnswer,
    GatewayWaitingApproval,
};
use agentstudio_gateway_contract::session_contract::SessionRef;
use agstui_driving_core::{
    ApprovalListState, ApprovalSlot, DecisionKey, DriveEffect, DriveEvent, run_with_budget,
};
use serde_json::{Value, json};
use std::sync::Arc;

fn approvals_visible(
    state: &Screen,
    target: &SessionRef,
) -> Result<bool, adapter_api::transport::Response> {
    if state
        .attachment
        .as_ref()
        .is_some_and(|a| a.projection.revoked())
    {
        return Err(refusal(403, "revoked"));
    }
    Ok(!state.archived.contains(target)
        && state
            .attachment
            .as_ref()
            .is_some_and(|a| a.target == *target && !a.projection.approvals_fenced()))
}

fn fresh_approval_items<'a>(
    state: &'a Screen,
    target: &SessionRef,
) -> Result<&'a [GatewayWaitingApproval], adapter_api::transport::Response> {
    if !approvals_visible(state, target)? {
        return Err(refusal(409, "transcript stale; refresh before deciding"));
    }
    state
        .core
        .approvals(target)
        .and_then(ApprovalSlot::fresh_items)
        .ok_or_else(|| refusal(409, "refresh approvals"))
}

fn plugin_decision_event(
    session: &str,
    offer: &GatewayWaitingApproval,
    answer: &GatewayApprovalAnswer,
) -> Option<(&'static str, Value)> {
    match (offer, answer) {
        (
            GatewayWaitingApproval::ProviderApproval { options, .. },
            GatewayApprovalAnswer::Approval { option_id },
        ) if (1..=16).contains(option_id) => {
            let mut matching = options.iter().filter(|option| option.id == *option_id);
            let option = matching.next()?;
            if matching.next().is_some() {
                return None;
            }
            let reply = match option.effect {
                GatewayOptionEffect::Allow if option.allow_always => PermissionReply::Always,
                GatewayOptionEffect::Allow => PermissionReply::Once,
                GatewayOptionEffect::Decline | GatewayOptionEffect::Abort => {
                    PermissionReply::Reject
                }
            };
            Some((
                "permission.replied",
                json!(PermissionRepliedData {
                    session_id: session.into(),
                    request_id: offer.request_id().into(),
                    reply,
                }),
            ))
        }
        (
            GatewayWaitingApproval::ProviderQuestion { .. },
            GatewayApprovalAnswer::Question { answer },
        ) => Some(match answer {
            GatewayQuestionAnswer::Answered { .. } => (
                "form.replied",
                json!(FormRepliedData {
                    id: offer.request_id().into(),
                    session_id: session.to_owned(),
                    answer: Default::default(),
                }),
            ),
            GatewayQuestionAnswer::Declined {} => (
                "form.cancelled",
                json!(FormCancelledData {
                    id: offer.request_id().into(),
                    session_id: session.to_owned(),
                }),
            ),
        }),
        _ => None,
    }
}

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
            match state.focused.clone() {
                Some(target) if approvals_visible(&state, &target)? => Some(
                    state
                        .core
                        .apply(DriveEvent::RefreshApprovals { target })
                        .pop(),
                ),
                _ => None,
            }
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
            // Wake an already visible screen before awaiting the replacement list.
            if self
                .lock()
                .core
                .approvals(&target)
                .is_some_and(ApprovalSlot::is_refreshing)
            {
                self.notify_change();
            }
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
                if !approvals_visible(state, &target)? {
                    return Ok(());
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
            json!({"location":{"directory":UNREPORTED_FOLDER},"data":data}),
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
            let items = fresh_approval_items(&state, &target)?;
            let mut matching = items.iter().filter(|item| item.request_id() == request);
            let item = matching
                .next()
                .ok_or_else(|| refusal(404, "request not visible"))?;
            if matching.next().is_some() {
                return Err(refusal(409, "ambiguous approval request"));
            }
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
        let (effect, (kind, data)) = {
            let mut state = self.lock();
            if state.focused.as_ref() != Some(&key.target) {
                return None;
            }
            let items = fresh_approval_items(&state, &key.target).ok()?;
            let mut matching = items
                .iter()
                .filter(|item| item.request_id() == key.request_id);
            let offer = matching.next()?;
            if matching.next().is_some() {
                return None;
            }
            let event = plugin_decision_event(&key.target.session_id, offer, &answer)?;
            let operation_id = match (state.core.pending_decisions().get(&key), retry) {
                (Some(p), Some(id)) if p.operation_id == id && p.answer == answer => id,
                (None, None) => self.fresh_id().ok()?,
                _ => return None,
            };
            let effect = state
                .core
                .apply(DriveEvent::SubmitDecision {
                    target: key.target,
                    request_id: key.request_id,
                    operation_id,
                    answer,
                })
                .pop();
            (effect, event)
        };
        let reply = self.finish_decision(effect).await.ok()?;
        if matches!(reply, ApprovalDecideReply::SavedDecision {}) {
            self.emit(kind, data);
        }
        Some(reply)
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
