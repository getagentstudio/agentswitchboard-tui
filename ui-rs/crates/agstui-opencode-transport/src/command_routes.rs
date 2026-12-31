use crate::{
    SwitchboardTransport,
    opencode_route_table::{json_response, refusal},
    opencode_transport::Reply,
};
use adapter_api::transport::Response;
use agentstudio_gateway_contract::session_command_wire::{
    SessionCommandOutcome, SessionCommandResult,
};
use agstui_driving_core::{
    CommandReplyOrigin, DriveEffect, DriveEvent, ValidatedCommandRequest,
    ValidatedInterruptRequest, run_with_budget,
};
use agstui_projection::router_reason_words as words;
use serde::Deserialize;
use serde_json::{Value, json};

#[path = "submission/first_prompt.rs"]
mod first_prompt;

#[derive(Deserialize)]
struct Prompt {
    text: String,
    id: Option<String>,
    delivery: Option<String>,
    #[serde(default)]
    files: Vec<adapter_api::generated::PromptInputFileAttachment>,
    #[serde(default)]
    agents: Vec<Value>,
    #[serde(default)]
    skills: Vec<crate::skill_prompt::SkillInput>,
    name: Option<String>,
}
pub(crate) fn recorded(result: &SessionCommandResult) -> bool {
    if !matches!(result.outcome, SessionCommandOutcome::OnRecord { .. }) {
        return false;
    }
    let Some(reply) = &result.router_reply else {
        return true;
    };
    matches!(
        reply.pointer("/ending/kind").and_then(Value::as_str),
        Some("received" | "queued" | "started" | "steered" | "stopRequested")
    )
}
impl SwitchboardTransport {
    pub(crate) fn fresh_id(&self) -> Result<String, Response> {
        let id = (self.next_id)();
        if agentstudio_link_core::request_ids::uuid_v7(&id) {
            Ok(id)
        } else {
            Err(refusal(500, "invalid UUIDv7 source"))
        }
    }
    pub async fn interrupt_turn(
        &self,
        target: &agentstudio_gateway_contract::session_contract::SessionRef,
        turn: &str,
    ) {
        let _ = self
            .send_command(&target.session_id, None, Some((target, turn)))
            .await;
    }
    // A delayed receipt and a direct send end the same Home retry.
    // Other commands on the session do not consume its first prompt.
    fn remember_result(
        &self,
        target: &agentstudio_gateway_contract::session_contract::SessionRef,
        result: &SessionCommandResult,
    ) {
        self.remember_files(target, result);
        self.learn_chat_state(target, result);
        if recorded(result) {
            let mut state = self.lock();
            if state
                .core
                .commands()
                .get(&result.command_id)
                .is_some_and(|command| {
                    command.target == *target
                        && command.kind == agstui_driving_core::CommandKind::Prompt
                })
            {
                state.selection.finish_start_for(target);
            }
        }
    }
    pub async fn check_status(
        &self,
        args: agentstudio_gateway_contract::session_command_wire::SessionCommandStatusArguments,
    ) {
        let target = args.target.clone();
        let command_id = args.command_id.clone();
        let gate = self.lock().recovery.status_read.clone();
        let _guard = gate.lock().await;
        if self
            .lock()
            .core
            .commands()
            .get(&command_id)
            .is_none_or(|c| c.target != target || !crate::prompt_recovery::uncertain(c))
        {
            return;
        }
        let origin = CommandReplyOrigin::StatusCheck;
        let result = run_with_budget(
            self.clock.as_ref(),
            agstui_driving_core::COMMAND_CALL_BUDGET,
            self.backend.command_status(args),
        )
        .await;
        if let Ok(reply) = &result
            && reply.command_id == command_id
        {
            self.remember_result(&target, reply);
        }
        let args =
            agentstudio_gateway_contract::session_command_wire::SessionCommandStatusArguments {
                target: target.clone(),
                command_id: command_id.clone(),
            };
        self.lock().core.apply(match result {
            Ok(result) if result.command_id == command_id => DriveEvent::CommandAnswered {
                target,
                origin,
                result,
            },
            _ => DriveEvent::CommandCallFailed {
                target,
                command_id,
                origin,
                cause: "status unavailable".into(),
            },
        });
        self.after_status(args);
        self.notify_change();
    }
    pub(crate) async fn command(&self, id: &str, body: Option<&[u8]>) -> Reply {
        // A cancelled wait may already have a replacement draft in this session.
        let held = self
            .lock()
            .selection
            .files
            .draft
            .as_ref()
            .filter(|draft| draft.session == id)
            .map(|draft| draft.restored.clone());
        let reply = self.send_command(id, body, None).await;
        if reply.is_err()
            && let Some(held) = held
        {
            self.lock()
                .selection
                .files
                .draft
                .take_if(|draft| draft.restored.same_channel(&held));
        }
        reply
    }
    async fn send_command(
        &self,
        id: &str,
        body: Option<&[u8]>,
        expected: Option<(
            &agentstudio_gateway_contract::session_contract::SessionRef,
            &str,
        )>,
    ) -> Reply {
        let mut command_id = self.fresh_id()?;
        let mut input = body
            .map(serde_json::from_slice::<Prompt>)
            .transpose()
            .map_err(|_| refusal(400, "invalid prompt"))?;
        if let Some(prompt) = &mut input {
            let state = self.lock();
            let target = state
                .focused
                .as_ref()
                .filter(|t| t.session_id == id)
                .ok_or_else(|| refusal(409, "session is not focused"))?;
            if let Some(reason) = state.selection.send_block(target) {
                return Err(crate::client_catalog::denied(reason));
            }
            if state.is_archived(target) {
                return Err(refusal(409, words::ARCHIVED));
            }
            prompt.text = crate::skill_prompt::prompt_text(
                std::mem::take(&mut prompt.text),
                prompt.name.as_deref(),
                &prompt.skills,
                state
                    .selection
                    .current
                    .as_ref()
                    .filter(|(session, _)| session == target)
                    .map(|(_, caps)| caps),
            )
            .map_err(crate::client_catalog::denied)?;
            if state.core.writing().pending(target, &prompt.text) {
                return Err(json_response(
                    409,
                    json!({"message":words::UNKNOWN_OUTCOME,"error":words::UNKNOWN_OUTCOME}),
                ));
            }
            if prompt.text.trim().is_empty() || !prompt.agents.is_empty() {
                return Err(refusal(400, "expected text prompt"));
            }

            if !matches!(prompt.delivery.as_deref(), None | Some("queue" | "steer")) {
                return Err(refusal(400, "unknown delivery"));
            }
        }
        let mut batch = if let Some(prompt) = &input {
            let prepared = self
                .prepare_files(id, &command_id, &prompt.text, &prompt.files)
                .await;
            self.lock().selection.files.refused = prepared.is_err();
            prepared?
        } else {
            None
        };
        let now = self.clock.now_unix_ms();
        let expires = now.saturating_add(60_000);
        let mut client_prompt = None;
        let (target, mut effect, success, mut first_prompt) = {
            let mut state = self.lock();
            let target = state
                .focused
                .clone()
                .filter(|t| t.session_id == id)
                .ok_or_else(|| refusal(409, "session is not focused"))?;
            if body.is_some()
                && state
                    .selection
                    .confirmations
                    .get(&target)
                    .is_some_and(crate::mode_change::Confirmation::blocks)
            {
                return Err(crate::client_catalog::denied("Mode not confirmed"));
            }
            if body.is_some()
                && let Some(reason) = state.selection.send_block(&target)
            {
                return Err(crate::client_catalog::denied(reason));
            }
            if body.is_some()
                && state
                    .attachment
                    .as_ref()
                    .is_some_and(|a| a.target == target && !state.connection.live())
            {
                return Err(json_response(
                    409,
                    json!({"message":words::DISCONNECTED,"error":words::DISCONNECTED}),
                ));
            }
            if state.is_archived(&target) {
                return Err(refusal(409, words::ARCHIVED));
            }
            if state
                .attachment
                .as_ref()
                .is_some_and(|a| a.projection.revoked())
            {
                return Err(refusal(403, "attachment revoked"));
            }
            let (event, success) = if let Some(prompt) = input {
                if state.core.writing().pending(&target, &prompt.text) {
                    return Err(json_response(
                        409,
                        json!({"message":words::UNKNOWN_OUTCOME,"error":words::UNKNOWN_OUTCOME}),
                    ));
                }
                if let Some(batch) = &batch {
                    batch.commit(&mut state)?;
                }
                // The Router refuses both start and steer until this turn settles.
                let turn = state
                    .attachment
                    .as_ref()
                    .filter(|a| a.target == target)
                    .and_then(|a| a.projection.running_turn_id());
                let delivery = if state
                    .core
                    .commands()
                    .values()
                    .any(|c| c.stopping_turn(&target, turn))
                {
                    "queue"
                } else {
                    prompt.delivery.as_deref().unwrap_or("steer")
                };
                let kind = match delivery {
                    "queue" => "queuePrompt",
                    "steer" => "autoPrompt",
                    _ => return Err(refusal(400, "unknown delivery")),
                };
                client_prompt = prompt
                    .id
                    .clone()
                    .map(|inbox_id| (inbox_id, delivery.to_owned(), prompt.text.clone()));
                let alias = prompt.id.unwrap_or_else(|| format!("msg_{command_id}"));
                let mut parts = vec![json!({"kind":"text","text":prompt.text})];
                if let Some(batch) = &batch {
                    parts.extend(
                        batch
                            .ids
                            .iter()
                            .map(|id| json!({"kind":"attachment","attachmentId":id})),
                    );
                }
                let request = json!({
                    "requestId":command_id,"displayAlias":alias,"expiresAtMs":expires,
                    "action":{"kind":kind,"parts":parts,"settings":{}}
                });
                let request = ValidatedCommandRequest::parse(
                    serde_json::from_value(request).map_err(|_| refusal(400, "invalid command"))?,
                )
                .map_err(|_| refusal(400, "invalid prompt"))?;
                if !state.core.writing_mut().submit(
                    target.clone(),
                    command_id.clone(),
                    prompt.text.clone(),
                ) {
                    return Err(refusal(409, words::UNKNOWN_OUTCOME));
                }
                let success = json!({"data":{
                    "type":"user","sessionID":id,"time":{"created":now},
                    "payload":{"text":prompt.text},"delivery":delivery,"id":alias
                }});
                (
                    DriveEvent::SubmitPrompt {
                        target: target.clone(),
                        request,
                        fallback_composer_text: Some(prompt.text),
                    },
                    success,
                )
            } else {
                let turn = state
                    .attachment
                    .as_ref()
                    .and_then(|a| a.projection.running_turn_id())
                    .ok_or_else(|| refusal(409, "no running turn"))?;
                let (session, captured) =
                    expected.ok_or_else(|| refusal(409, "named turn required"))?;
                if session != &target
                    || captured != turn
                    || state.attachment.as_ref().is_none_or(|a| {
                        a.projection.needs_fresh_cut() || a.projection.as_of().is_none()
                    })
                {
                    return Err(refusal(409, "turn changed"));
                }
                let request = json!({"requestId":command_id,"expiresAtMs":expires,"action":{"kind":"interruptTurn","targetTurnId":captured}});
                let request = ValidatedInterruptRequest::parse(
                    serde_json::from_value(request)
                        .map_err(|_| refusal(400, "invalid interrupt"))?,
                )
                .map_err(|_| refusal(400, "missing turn"))?;
                (
                    DriveEvent::RequestInterrupt {
                        target: target.clone(),
                        request,
                    },
                    json!({"interrupted":true}),
                )
            };
            let first_prompt = first_prompt::FirstPrompt::capture(&state, &event);
            (target, state.core.apply(event).pop(), success, first_prompt)
        };
        let mac = self.session_mac(&target);
        let result = loop {
            let response = self
                .submit_effect(target.clone(), command_id.clone(), effect)
                .await;
            if body.is_some() {
                self.reconcile_writing(&target, &command_id, false);
                self.schedule_status(target.clone(), command_id);
            }
            let result = response?;
            let Some(start) = &mut first_prompt else {
                break result;
            };
            let Some((id, next)) = start.retry(self, &result.outcome).await? else {
                break result;
            };
            command_id = id;
            effect = Some(next);
        };
        let accepted = recorded(&result);
        if !accepted {
            let reason = match result.outcome {
                SessionCommandOutcome::Refused { reason } => words::command_refused(reason).into(),
                SessionCommandOutcome::NotTaken { reason } => words::not_taken(reason, &mac),
                SessionCommandOutcome::Unknown { .. }
                | SessionCommandOutcome::UnknownCommand
                | SessionCommandOutcome::CannotTellYet
                | SessionCommandOutcome::Unreachable => words::UNKNOWN_OUTCOME.into(),
                _ => result
                    .router_reply
                    .as_ref()
                    .and_then(|r| r.pointer("/ending/reason")?.as_str())
                    .map(words::refusal)
                    .unwrap_or_else(|| words::UNKNOWN_OUTCOME.to_owned()),
            };
            return Err(json_response(409, json!({"error":reason,"message":reason})));
        }
        if let Some(text) = success
            .pointer("/data/payload/text")
            .and_then(Value::as_str)
        {
            let mut screen = self.lock();
            if let Some((_, created)) = screen
                .selection
                .alias
                .as_ref()
                .filter(|(_, real)| real.session_id == id)
            {
                let created = created.clone();
                self.learn_name(
                    &mut screen,
                    &created,
                    crate::session_names::NameSource::Prompt(text),
                );
            }
        }
        if let Some(batch) = &mut batch {
            batch.accepted();
        }
        if let Some((inbox_id, delivery, text)) = client_prompt {
            // Only the observed Router item belongs in transcript history.
            self.emit(
                "session.inbox.enqueued",
                json!({
                    "sessionID": id, "inboxID": inbox_id,
                    "item": {"type": "user", "delivery": delivery, "payload": {"text": text}}
                }),
            );
            self.emit(
                "session.inbox.cancelled",
                json!({"sessionID": id, "inboxID": inbox_id}),
            );
        }
        Ok(json_response(200, success))
    }
    pub(crate) async fn submit_effect(
        &self,
        target: agentstudio_gateway_contract::session_contract::SessionRef,
        command_id: String,
        effect: Option<DriveEffect>,
    ) -> Result<SessionCommandResult, Response> {
        self.notify_change();
        let (call, budget) = match effect {
            Some(DriveEffect::SubmitCommand { arguments, budget }) => {
                (self.backend.submit_command(arguments), budget)
            }
            Some(DriveEffect::InterruptCommand { arguments, budget }) => {
                (self.backend.interrupt_command(arguments), budget)
            }
            _ => return Err(refusal(409, "command rejected")),
        };
        let origin = CommandReplyOrigin::Submit;
        let mut pending = PendingEffect::new(
            self,
            DriveEvent::CommandCallFailed {
                target: target.clone(),
                command_id: command_id.clone(),
                origin,
                cause: "command outcome unknown".into(),
            },
        );
        let result = run_with_budget(self.clock.as_ref(), budget, call)
            .await
            .map_err(|error| {
                #[cfg(test)]
                eprintln!("command submission failed: {error}");
                pending.finish(DriveEvent::CommandCallFailed {
                    target: target.clone(),
                    command_id: command_id.clone(),
                    origin,
                    cause: error.to_string(),
                });
                json_response(
                    502,
                    json!({"error":words::UNKNOWN_OUTCOME,"message":words::UNKNOWN_OUTCOME}),
                )
            })?;
        if result.command_id != command_id {
            return Err(refusal(502, "mismatched command id"));
        }
        if matches!(result.outcome,SessionCommandOutcome::Unknown{cause:agentstudio_gateway_contract::session_command_wire::UnknownCommandCause::RouterUnavailable}){self.mark_router_down(&target);}
        self.remember_result(&target, &result);
        pending.finish(DriveEvent::CommandAnswered {
            target,
            origin,
            result: result.clone(),
        });
        Ok(result)
    }
}

/// Cancellation after a send leaves the command pollable or the decision retryable.
pub(crate) struct PendingEffect<'a> {
    owner: &'a SwitchboardTransport,
    failure: Option<DriveEvent>,
}
impl<'a> PendingEffect<'a> {
    pub fn new(owner: &'a SwitchboardTransport, failure: DriveEvent) -> Self {
        Self {
            owner,
            failure: Some(failure),
        }
    }
    pub fn finish(&mut self, reply: DriveEvent) {
        self.failure = None;
        self.owner.lock().core.apply(reply);
        self.owner.notify_change();
    }
}
impl Drop for PendingEffect<'_> {
    fn drop(&mut self) {
        if let Some(failure) = self.failure.take() {
            self.owner.lock().core.apply(failure);
            self.owner.notify_change();
        }
    }
}
