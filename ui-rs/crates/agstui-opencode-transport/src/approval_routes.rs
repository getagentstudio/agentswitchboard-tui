use crate::{
    SwitchboardTransport, UNREPORTED_FOLDER,
    approval_forms::{form_answer, question_form, settled_form_event},
    approval_reads::{ApprovalBaseline, ApprovalRead, ApprovalTrigger},
    command_routes::PendingEffect,
    opencode_route_table::{json_response, refusal},
    opencode_transport::{Reply, Screen},
};
use agentstudio_gateway_contract::local_approval_wire::{
    ApprovalDecideReply, GatewayApprovalAnswer, GatewayQuestionAnswer, GatewayWaitingApproval,
    SessionApprovalsArguments,
};
use agentstudio_gateway_contract::session_contract::SessionRef;
use agstui_driving_core::{
    ApprovalListState, ApprovalSlot, DecisionKey, DriveEffect, DriveEvent, run_with_budget,
};
use agstui_projection::router_reason_words as words;
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) fn reserve_read(
    state: &mut Screen,
    target: SessionRef,
) -> Result<(SessionApprovalsArguments, std::time::Duration, u64), adapter_api::transport::Response>
{
    let Some(DriveEffect::ListApprovals {
        arguments,
        budget,
        generation,
    }) = state
        .core
        .apply(DriveEvent::RefreshApprovals { target })
        .pop()
    else {
        return Err(refusal(409, "refresh rejected"));
    };
    Ok((arguments, budget, generation))
}

fn approval_list_changed(state: &Screen, baseline: &ApprovalBaseline) -> bool {
    let slot = state
        .focused
        .as_ref()
        .and_then(|target| state.core.approvals(target));
    baseline.changed(slot)
}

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
    Ok(state.connection.live()
        && state.selection.send_block(target).is_none()
        && !state.is_archived(target)
        && state
            .attachment
            .as_ref()
            .is_some_and(|a| a.target == *target && !a.projection.approvals_fenced()))
}

fn fresh_approval_items<'a>(
    state: &'a Screen,
    target: &SessionRef,
) -> Result<&'a [GatewayWaitingApproval], adapter_api::transport::Response> {
    if !approvals_visible(state, target).map_err(|_| form_error(401, words::QUESTION_HIDDEN))? {
        return Err(form_error(409, words::QUESTION_STALE));
    }
    state
        .core
        .approvals(target)
        .and_then(ApprovalSlot::fresh_items)
        .ok_or_else(|| form_error(409, words::QUESTION_STALE))
}

use crate::approval_reads::answer_offered;

fn form_error(status: u16, message: &str) -> adapter_api::transport::Response {
    json_response(status, json!({"message":message}))
}

impl SwitchboardTransport {
    // A follow owns this loop. Losing the follow drops the sleep or the
    // in-flight read. Only an approvalsChanged record supplies a retry baseline.
    fn requests_unreadable(&self) -> bool {
        let state = self.lock();
        state.focused.as_ref().and_then(|target|state.core.approvals(target))
            .is_some_and(|slot|matches!(&slot.state,ApprovalListState::Unavailable{reason,..} if reason != agentstudio_gateway_contract::local_approval_wire::NO_APPROVAL_SOURCE))
    }

    pub(crate) async fn follow_approvals(&self, generation: u64, wake: &tokio::sync::Notify) {
        use futures_util::FutureExt;
        use std::time::Duration;
        const PAUSES: [u64; 5] = [1, 2, 4, 8, 15];
        let mut retry: Option<(ApprovalBaseline, usize)> = None;
        let mut failures = 0;
        loop {
            if retry.as_ref().is_some_and(|(_, i)| *i >= PAUSES.len()) {
                retry = None;
            }
            let delay = retry
                .as_ref()
                .map(|(_, i)| *i)
                .or_else(|| self.requests_unreadable().then_some(failures));
            let timer = if let Some(seconds) = delay.and_then(|i| PAUSES.get(i)) {
                let deadline = self.clock.now().after(Duration::from_secs(*seconds));
                tokio::select! {
                    biased;
                    () = wake.notified() => false,
                    () = self.clock.sleep_until(deadline) => true,
                }
            } else {
                retry = None;
                wake.notified().await;
                false
            };
            // Never sleep holding the manual refresh lock. Collect all hints
            // queued behind that lock, leaving arrivals during this read pending.
            let _refresh = self.approval_refresh.lock().await;
            let revision = {
                let mut state = self.lock();
                if state.generation != generation {
                    return;
                }
                let Some(active) = state.attachment.as_mut() else {
                    return;
                };
                let _ = wake.notified().now_or_never();
                let trigger = active.pending_approval_read.take();
                // A failed manual read wakes this loop only to arm its backoff.
                if !timer {
                    failures = 0;
                }
                if !timer && trigger.is_none() {
                    retry = None;
                    continue;
                }
                if timer
                    && trigger.is_none()
                    && retry.is_none()
                    && !matches!(
                        state
                            .focused
                            .as_ref()
                            .and_then(|t| state.core.approvals(t))
                            .map(|s| &s.state),
                        Some(ApprovalListState::Unavailable { .. })
                    )
                {
                    continue;
                }
                if let Some(ApprovalTrigger::Hint(before)) = trigger {
                    failures = 0;
                    // During a repeat, either request could explain the next change.
                    let baseline = if retry.is_some() {
                        ApprovalBaseline::NotKnown
                    } else {
                        before
                    };
                    retry = Some((baseline, 0));
                } else if let Some((before, index)) = &mut retry {
                    if approval_list_changed(&state, before) {
                        retry = None;
                        if timer {
                            continue;
                        }
                    } else if timer {
                        *index += 1;
                    }
                }
                state.focus_revision.clone()
            };
            let kind = if retry.is_some() {
                ApprovalRead::Hint
            } else {
                ApprovalRead::Follow
            };
            let _ = self.read_approvals(kind, revision).await;
            if !self.requests_unreadable() {
                failures = 0;
            } else if timer {
                failures = retry.as_ref().map_or(failures + 1, |(_, index)| *index);
                if failures >= PAUSES.len() {
                    self.update_screen(|state| {
                        if state.generation == generation
                            && let Some(target) = state.focused.clone()
                        {
                            state
                                .core
                                .exhaust_approval_retries(&target, self.clock.now_unix_ms());
                        }
                    });
                }
            }
            if let Some((before, _)) = &retry
                && approval_list_changed(&self.lock(), before)
            {
                retry = None;
            }
        }
    }

    pub fn refresh_visible_approvals<'a>(
        &'a self,
        target: &'a SessionRef,
        seen: u64,
    ) -> impl Future<Output = ()> + 'a {
        self.refresh_visible_approvals_since(target, seen, self.clock.now())
    }

    /// The dialog may paint before the refresh task gets its first poll.
    pub async fn refresh_visible_approvals_since(
        &self,
        target: &SessionRef,
        seen: u64,
        opened: agentstudio_link_core::LinkInstant,
    ) {
        let read = self.join_approval_read(target, seen);
        tokio::pin!(read);
        let deadline = opened.after(std::time::Duration::from_secs(10));
        tokio::select! {
            biased;
            ()=&mut read=>return,
            ()=self.clock.sleep_until(deadline)=>{}
        }
        let revision = self.lock().focus_revision.clone();
        self.update_screen(|state| {
            if let Some(a) = state.attachment.as_mut().filter(|a| &a.target == target) {
                a.approval_slow = true;
            }
        });
        read.await;
        self.update_screen(|state| {
            if Arc::ptr_eq(&revision, &state.focus_revision)
                && let Some(a) = state.attachment.as_mut()
            {
                a.approval_slow = false;
            }
        });
    }

    pub fn approvals_slow(&self) -> bool {
        self.lock()
            .attachment
            .as_ref()
            .is_some_and(|a| a.approval_slow)
    }

    async fn join_approval_read(&self, target: &SessionRef, seen: u64) {
        let (revision, follow) = {
            let state = self.lock();
            if state.focused.as_ref() != Some(target) {
                return;
            }
            (
                state.focus_revision.clone(),
                state
                    .attachment
                    .as_ref()
                    .and_then(|a| a.approval_wake.clone()),
            )
        };
        // A read that began between opening the dialog and dispatching
        // this action also answers the person who opened requests.
        let _refresh = self.approval_refresh.lock().await;
        // The event stream owns the read. If it closed while this task
        // waited, its cancellation must not dispatch another request.
        if follow.is_some_and(|wake| wake.upgrade().is_none()) {
            return;
        }
        if self
            .lock()
            .core
            .approvals(target)
            .is_some_and(|slot| match &slot.state {
                ApprovalListState::Ready { generation, .. }
                | ApprovalListState::Unavailable { generation, .. } => *generation > seen,
                ApprovalListState::Unknown => false,
            })
        {
            return;
        }
        let _ = self.read_approvals(ApprovalRead::List, revision).await;
    }

    /// Reads the waiting requests again for the approval dialog, and with `form` also gives OpenCode the
    /// questions to show as forms. Approvals are only for the dialog, so without `form` the rows are empty.
    pub(crate) async fn approvals(&self, form: bool) -> Reply {
        // A queued read belongs to the original focus, even across a detach and reopen.
        let revision = self.lock().focus_revision.clone();
        let _refresh = self.approval_refresh.lock().await;
        self.read_approvals(
            if form {
                ApprovalRead::Forms
            } else {
                ApprovalRead::List
            },
            revision,
        )
        .await
    }

    async fn read_approvals(&self, kind: ApprovalRead, revision: Arc<()>) -> Reply {
        let mut data = Vec::new();
        let refresh = {
            let mut state = self.lock();
            if !Arc::ptr_eq(&revision, &state.focus_revision) {
                return Err(refusal(409, "session changed"));
            }
            match state.focused.clone() {
                Some(target) if approvals_visible(&state, &target)? => {
                    // A host reread of questions can race Enter just like a hint.
                    // Publish its generation with the reply. Keep the refresh
                    // fence for permissions and live transcript changes.
                    if state
                        .core
                        .approvals(&target)
                        .and_then(ApprovalSlot::fresh_items)
                        .is_some_and(|items| kind.keeps_offer_visible(items))
                    {
                        Some((
                            SessionApprovalsArguments { target },
                            agstui_driving_core::APPROVAL_CALL_BUDGET,
                            None,
                        ))
                    } else {
                        let (arguments, budget, generation) = reserve_read(&mut state, target)?;
                        Some((arguments, budget, Some(generation)))
                    }
                }
                _ => None,
            }
        };
        if let Some((arguments, budget, generation)) = refresh {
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
                if matches!(kind, ApprovalRead::Follow) {
                    crate::approval_reads::REQUEST_WAIT
                } else {
                    budget
                },
                self.backend.list_approvals(arguments),
            )
            .await;
            self.update_screen(|state| {
                if !Arc::ptr_eq(&revision, &state.focus_revision)
                    || state.focused.as_ref() != Some(&target)
                {
                    return Err(refusal(409, "session changed"));
                }
                if !approvals_visible(state, &target)? {
                    return Ok(());
                }
                // A background read publishes its generation and result together,
                // only after rechecking the original focus and transcript fences.
                let generation = match generation {
                    Some(generation) => generation,
                    None => reserve_read(state, target.clone())?.2,
                };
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
                state.core.apply(event);
                let Some(ApprovalListState::Ready {
                    items,
                    generation: current,
                }) = state.core.approvals(&target).map(|s| &s.state)
                else {
                    if matches!(kind, ApprovalRead::List | ApprovalRead::Forms)
                        && let Some(wake) = state
                            .attachment
                            .as_ref()
                            .and_then(|a| a.approval_wake.as_ref()?.upgrade())
                    {
                        wake.notify_one();
                    }
                    return Err(refusal(502, "approvals unavailable"));
                };
                if *current != generation {
                    return Err(refusal(409, "superseded refresh"));
                }
                // The location's initial form sync may have finished before focus.
                // Publish committed questions on follow and refresh too. OpenCode
                // deduplicates forms by owner and id without replacing the draft.
                for row in items
                    .iter()
                    .filter_map(|item| question_form(&target.session_id, item))
                {
                    if !matches!(kind, ApprovalRead::List) {
                        self.emit("form.created", json!({"form":row}));
                    }
                    if matches!(kind, ApprovalRead::Forms) {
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

    pub(crate) async fn answer_form(
        &self,
        session: &str,
        request: &str,
        body: Option<&[u8]>,
    ) -> Reply {
        let input = body
            .map(serde_json::from_slice::<Value>)
            .transpose()
            .map_err(|_| form_error(400, words::QUESTION_INVALID))?;
        let (effect, event) = {
            let mut state = self.lock();
            let target = state
                .focused
                .clone()
                .filter(|t| t.session_id == session)
                .ok_or_else(|| form_error(409, words::QUESTION_CHAT))?;
            let items = fresh_approval_items(&state, &target)?;
            let mut matching = items.iter().filter(|item| item.request_id() == request);
            let item = matching
                .next()
                .ok_or_else(|| form_error(404, words::QUESTION_CHANGED))?;
            if matching.next().is_some() {
                return Err(form_error(409, words::QUESTION_AMBIGUOUS));
            }
            let answer = match &input {
                Some(value) => form_answer(item, value)
                    .ok_or_else(|| form_error(400, words::QUESTION_INVALID))?,
                None if matches!(item, GatewayWaitingApproval::ProviderQuestion { .. }) => {
                    GatewayApprovalAnswer::Question {
                        answer: GatewayQuestionAnswer::Declined {},
                    }
                }
                None => return Err(form_error(404, words::QUESTION_CHANGED)),
            };
            let event = match input {
                Some(value) => Some((
                    "form.replied",
                    json!({"id":request,"sessionID":session,"answer":value.get("answer")}),
                )),
                None => settled_form_event(session, request, &answer),
            };
            if let GatewayApprovalAnswer::Question { answer } = &answer
                && !answer.fits_limit()
            {
                return Err(json_response(
                    400,
                    json!({"message": agentstudio_gateway_contract::local_approval_wire::ANSWER_TOO_LONG}),
                ));
            }
            let key = DecisionKey {
                target: target.clone(),
                request_id: request.into(),
            };
            let operation_id = match state.core.pending_decisions().get(&key) {
                Some(p) => p.operation_id.clone(),
                None => self
                    .fresh_id()
                    .map_err(|_| form_error(409, words::QUESTION_OFFLINE))?,
            };
            let effect = state.core.apply(DriveEvent::SubmitDecision {
                target,
                request_id: request.into(),
                operation_id,
                answer,
            });
            (effect.into_iter().next(), event)
        };
        let reply = self.finish_decision(effect).await?;
        if let Some(message) = words::question_refusal(&reply) {
            return Err(form_error(409, message));
        }
        if let Some((kind, data)) = event {
            self.emit(kind, data);
        }
        Ok(json_response(204, Value::Null))
    }

    pub async fn submit_answer(
        &self,
        key: DecisionKey,
        answer: GatewayApprovalAnswer,
        retry: Option<String>,
    ) -> Option<ApprovalDecideReply> {
        let (effect, settled_form) = {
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
            if !answer_offered(offer, &answer) {
                return None;
            }
            let settled_form = settled_form_event(&key.target.session_id, &key.request_id, &answer);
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
            (effect, settled_form)
        };
        let reply = self.finish_decision(effect).await.ok()?;
        if matches!(reply, ApprovalDecideReply::SavedDecision {})
            && let Some((kind, data)) = settled_form
        {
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
            return Err(form_error(409, words::QUESTION_PENDING));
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
        .map_err(|_| form_error(409, words::QUESTION_UNKNOWN))?;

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
