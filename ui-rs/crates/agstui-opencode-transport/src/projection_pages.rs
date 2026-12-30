use crate::{
    SwitchboardTransport,
    attached_session::Attachment,
    missed_messages::ShownMessages,
    opencode_route_table::{MessageRoute, json_response, refusal},
    opencode_transport::{Reply, Screen},
    page_cursors::PageQuery,
    page_in_flight::PagePurpose,
    page_steps::{PageGoal, PageJob, PageStep, retired_pin},
};
use adapter_api::{error::TaggedError, generated::MessageNotFoundError, transport::Response};
use agstui_driving_core::DriveEvent;
use agstui_projection::{PageSelectorKind, SessionProjection, WindowDelta};
use serde_json::json;

// Decode one path segment exactly once. A literal '+' is part of the ID.
pub(crate) fn decode_path_segment(segment: &str) -> Option<String> {
    let mut decoded = Vec::with_capacity(segment.len());
    let mut bytes = segment.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)?;
            let low = char::from(bytes.next()?).to_digit(16)?;
            decoded.push(u8::try_from(high * 16 + low).ok()?);
        } else {
            decoded.push(byte);
        }
    }
    String::from_utf8(decoded).ok()
}

impl SwitchboardTransport {
    /// Claim the one post-layout scroll for this focused attachment.
    pub fn take_tail_reattached(&self, session_id: &str) -> bool {
        let mut state = self.lock();
        let Screen {
            focused,
            attachment,
            ..
        } = &mut *state;
        attachment.as_mut().is_some_and(|a| {
            a.target.session_id == session_id
                && focused.as_ref() == Some(&a.target)
                && !a.projection.newer_trimmed()
                && std::mem::take(&mut a.reattached_tail)
        })
    }

    pub(crate) fn detach_locked(&self, state: &mut Screen) {
        state.store_lagged = false;
        state.selection.admission_alias = None;
        state.selection.mention_search = None;
        state.selection.files.cancel();
        state.selection.effort = Default::default();
        state.selection.model = Default::default();
        state.selection.choices_read = Default::default();
        state.selection.codex_probe = Default::default();
        state.focus_revision = Default::default();
        if !state.connection.relay_closed() {
            state.connection = Default::default();
        }
        if let Some(a) = state.attachment.take() {
            if !a.projection.revoked() && !a.labels.turns.is_empty() {
                state
                    .detached_models
                    .insert(a.target.clone(), a.labels.turns);
            }
            let target = a.projection.detach();
            state.core.apply(DriveEvent::SessionDetached { target });
            self.attached.send_replace(None);
        } else if let Some(target) = state.focused.take() {
            state.core.apply(DriveEvent::SessionDetached { target });
        }
        state.focused = None;
    }
    pub fn detach(&self) {
        self.detach_locked(&mut self.lock());
        self.notify_change();
    }
    pub fn with_projection<T>(&self, read: impl FnOnce(&SessionProjection) -> T) -> Option<T> {
        self.lock().attachment.as_ref().map(|a| read(&a.projection))
    }

    /// A search hit names one item, but the transcript renders the whole message group.
    pub fn message_stable_id_for_item(
        &self,
        target: &agentstudio_gateway_contract::session_contract::SessionRef,
        item_id: &str,
    ) -> Option<String> {
        let state = self.lock();
        let attachment = state.attachment.as_ref().filter(|a| &a.target == target)?;
        attachment
            .projection
            .messages()
            .iter()
            .find(|message| message.items.iter().any(|item| item.item_id() == item_id))
            .map(|message| message.stable_id.clone())
    }

    /// Resolve the gateway item to the message group that OpenCode can center.
    pub fn search_window_for_item(
        &self,
        target: &agentstudio_gateway_contract::session_contract::SessionRef,
        item_id: &str,
    ) -> Option<opencode_store::Window> {
        self.message_stable_id_for_item(target, item_id)
            .map(opencode_store::Window::Around)
    }

    fn begin_page(&self, id: &str, query: PageQuery) -> Result<(PageJob, PageStep), Response> {
        let mut state = self.lock();
        let target = state
            .focused
            .as_ref()
            .filter(|t| t.session_id == id)
            .cloned()
            .ok_or_else(|| refusal(409, "session is not focused"))?;
        let blocked = state.selection.send_block(&target);
        let state_missing_catalog = state.selection.current.is_none();
        if let Some(a) = state.attachment.as_mut() {
            if a.target != target || a.projection.revoked() {
                return Err(refusal(403, "attachment unavailable"));
            }
            if let PageQuery::Cursor { token, limit } = query {
                let mut job = PageJob::new(PageGoal::Newest);
                let step = job.answer_edge(a, &token, limit)?;
                return Ok((job, step));
            }
            let mut job = PageJob::new(PageGoal::Newest);
            if let Some(reason) = blocked
                && state_missing_catalog
            {
                return Ok((job, PageStep::Ready(a.unavailable_page(reason))));
            }
            if let Some(reason) = &a.unavailable_reason {
                let page = a.unavailable_page(reason);
                return Ok((job, PageStep::Ready(page)));
            }
            let jump_published =
                std::mem::take(&mut a.jump_published) && !a.projection.needs_fresh_cut();
            let step = if !jump_published {
                a.started_live_messages.clear();
                let request = a.projection.refresh_newest();
                PageStep::Read(a.send_page(request, PagePurpose::Transcript))
            } else {
                job.next_step(a)?
            };
            return Ok((job, step));
        }
        if matches!(query, PageQuery::Cursor { .. }) {
            return Err(refusal(409, "stale cursor"));
        }
        state.generation = state
            .generation
            .checked_add(1)
            .ok_or_else(|| refusal(409, "attachment generation exhausted"))?;
        let (projection, ticket, args) =
            SessionProjection::open(target.clone(), state.generation, self.limits)
                .map_err(|_| refusal(409, "invalid attachment"))?;
        let mut attachment = Attachment::new(target.clone(), projection, self.clock.now_unix_ms());
        if let Some(turns) = state.detached_models.remove(&target) {
            attachment.labels.turns = turns;
        }
        attachment.fork_row = state
            .forks
            .get(&target)
            .map(|origin| origin.row(attachment.opened_at_ms));
        if let Some(reason) = blocked
            && state_missing_catalog
        {
            attachment.projection.cancel_in_flight(ticket);
            let response = attachment.unavailable_page(reason);
            state.attachment = Some(attachment);
            return Ok((PageJob::new(PageGoal::Newest), PageStep::Ready(response)));
        }
        let request = attachment.send_page((ticket, args), PagePurpose::Transcript);
        state.attachment = Some(attachment);
        // Show existing history without waiting on the model picker. An
        // unprobed Codex session may have no Router log to follow.
        if state.action_block(&target).is_none() && !state.selection.awaiting_codex(&target) {
            self.attached.send_replace(Some((state.generation, target)));
        }
        Ok((PageJob::new(PageGoal::Newest), PageStep::Read(request)))
    }

    pub(crate) fn message(&self, id: &str, message_id: &str) -> Reply {
        let state = self.lock();
        let target = state
            .focused
            .as_ref()
            .filter(|target| target.session_id == id)
            .ok_or_else(|| refusal(409, "session is not focused"))?;
        let attachment = state
            .attachment
            .as_ref()
            .filter(|a| &a.target == target && !a.projection.revoked())
            .ok_or_else(|| refusal(403, "attachment unavailable"))?;
        let message_id =
            decode_path_segment(message_id).ok_or_else(|| refusal(400, "invalid message ID"))?;
        let Some(row) = attachment
            .projection
            .messages()
            .iter()
            .chain(
                attachment
                    .first_window
                    .iter()
                    .flat_map(|first| first.messages.messages()),
            )
            .find(|message| message.stable_id == message_id)
            .and_then(|message| {
                let mut row = attachment
                    .labels
                    .message_row(message, attachment.opened_at_ms)?;
                attachment.labels.label(&mut row, message);
                Some(row)
            })
        else {
            return Err(json_response(
                404,
                json!(MessageNotFoundError {
                    tag: MessageNotFoundError::TAG.into(),
                    session_id: id.into(),
                    message_id,
                    message: "message not found".into(),
                }),
            ));
        };
        Ok(json_response(200, json!({"data":row})))
    }

    pub(crate) async fn page(&self, route: MessageRoute<'_>, query: PageQuery) -> Reply {
        match route {
            MessageRoute::Message(id, message_id) => self.message(id, message_id),
            MessageRoute::Page(id) => {
                if let PageQuery::Oldest { limit } = query
                    && !self.codex_disconnected(id)
                    && let Some(reply) = self.first_page(id, limit).await
                {
                    return reply;
                }
                let (job, step) = self.begin_page(id, query)?;
                job.finish(self, step).await
            }
        }
    }
}

impl PageJob {
    /// Reads until the goal is met, and answers with its page.
    pub(crate) async fn finish(
        mut self,
        transport: &SwitchboardTransport,
        mut step: PageStep,
    ) -> Reply {
        loop {
            let request = match step {
                PageStep::Ready(response) => return Ok(response),
                PageStep::Read(request) => request,
            };
            let target = request.args.target.clone();
            let open_id = request.ticket.open_id;
            let shown = |state: &Screen| {
                state.focused.as_ref() == Some(&target) && state.generation == open_id
            };
            let Some((pending, answer)) = transport.exchange_page(request).await else {
                return Err(refusal(
                    409,
                    if shown(&transport.lock()) {
                        "superseded page"
                    } else {
                        "session changed"
                    },
                ));
            };
            if answer.is_err() && matches!(self.goal, PageGoal::Newest) {
                let probe = {
                    let screen = transport.lock();
                    shown(&screen) && screen.selection.awaiting_codex(&target)
                };
                if probe {
                    transport.load_focused_choices(&target.session_id).await;
                }
            }
            // Taken after the pending read, which locks the screen itself as it ends.
            let mut state = transport.lock();
            if !shown(&state) {
                return Err(refusal(409, "session changed"));
            }
            let codex_disconnected = state.selection.send_block(&target).is_some();
            let archived = state.is_archived(&target);
            let can_follow = !archived
                && !codex_disconnected
                && !state.selection.awaiting_codex(&target)
                && !state.connection.relay_closed();
            let live = state.connection.live();
            let a = state
                .attachment
                .as_mut()
                .ok_or_else(|| refusal(409, "detached"))?;
            if a.target != target || a.projection.revoked() {
                return Err(refusal(403, "attachment unavailable"));
            }
            let reply = match answer {
                Ok(reply) => reply,
                Err(err) => {
                    let cause = crate::follow_recovery::loss_cause(&err);
                    let error = err.to_string();
                    let failed = a.projection.fail_in_flight(pending.ticket.clone(), error);
                    if matches!(failed, WindowDelta::IgnoredStale) {
                        return Err(refusal(409, "superseded page"));
                    }
                    if a.projection.as_of().is_some() || !matches!(self.goal, PageGoal::Newest) {
                        return Err(refusal(502, "page unavailable"));
                    }
                    if archived {
                        let reason =
                            agstui_projection::router_reason_words::ARCHIVED_HISTORY_UNAVAILABLE;
                        a.unavailable_reason = Some(reason.into());
                        return Ok(a.unavailable_page(reason));
                    }
                    let reason = if codex_disconnected {
                        agstui_projection::router_reason_words::CODEX_DISCONNECTED
                    } else {
                        crate::READ_FAILED
                    };
                    if !codex_disconnected {
                        a.unavailable_reason = Some(reason.into());
                    }
                    let response = a.unavailable_page(reason);
                    let lost = !live;
                    if codex_disconnected {
                        transport.attached.send_replace(None);
                    } else if can_follow && transport.attached.borrow().is_none() {
                        transport
                            .attached
                            .send_replace(Some((open_id, target.clone())));
                    }
                    drop(state);
                    if !lost
                        && !codex_disconnected
                        && let Some(cause) = cause
                    {
                        transport.restart_after_loss(&target, cause);
                    } else if !lost && !codex_disconnected {
                        transport.mark_link_down(&target);
                    }
                    return Ok(response);
                }
            };
            let was_blocked = a.projection.newest_too_large();
            let was_trimmed = a.projection.newer_trimmed();
            let needed_fresh_cut = a.projection.needs_fresh_cut();
            let next = if let Some(reason) = retired_pin(&pending.ticket, &reply) {
                a.projection.cancel_in_flight(pending.ticket.clone());
                self.fresh_cut(a, &format!("StartAgain {{ reason: {reason:?} }}"))
            } else {
                // Only a request for the newest page carries what a fresh cut holds.
                let shown = (pending.ticket.selector_kind != PageSelectorKind::OlderThan
                    && !matches!(self.goal, PageGoal::Newest))
                .then(|| ShownMessages::of(a));
                match a.publish_page(&pending.ticket, reply) {
                    Ok(()) => {
                        a.labels.usage = crate::usage_readings::UsageWindow::read(&a.projection);
                        if let Some(shown) = shown {
                            shown.emit_missed(transport, a);
                        }
                        self.next_step(a)
                    }
                    Err(refused) => Err(refused.response()),
                }
            };
            let blocked_changed = was_blocked || a.projection.newest_too_large();
            let newer_trimmed = a.projection.newer_trimmed();
            if matches!(self.goal, PageGoal::Newest)
                && pending.ticket.selector_kind == PageSelectorKind::Newest
                && matches!(next, Ok(PageStep::Ready(_)))
                && was_trimmed
                && !newer_trimmed
                && !a.projection.newest_too_large()
            {
                a.reattached_tail = true;
            }
            let restart_follow = needed_fresh_cut && !a.projection.needs_fresh_cut();
            if can_follow
                && live
                && (restart_follow || transport.attached.borrow().is_none() && next.is_ok())
            {
                // The page replaces messages. Only a fresh observation replays the paused queue.
                transport.attached.send_replace(Some((open_id, target)));
            }
            let named = transport.name_from_history(&mut state);
            drop(state);
            if named || blocked_changed || restart_follow || was_trimmed != newer_trimmed {
                transport.notify_change();
            }
            step = next?;
        }
    }
}

#[cfg(test)]
#[path = "projection_pages_test.rs"]
mod tests;
