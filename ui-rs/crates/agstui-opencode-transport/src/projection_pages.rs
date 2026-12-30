use crate::{
    SwitchboardTransport,
    attached_session::Attachment,
    missed_messages::ShownMessages,
    opencode_route_table::{MessageRoute, json_response, refusal},
    opencode_transport::{Reply, Screen},
    page_cursors::PageQuery,
    page_in_flight::PagePurpose,
    page_steps::{PageGoal, PageJob, PageStep, page_failure},
};
use adapter_api::{error::TaggedError, generated::MessageNotFoundError, transport::Response};
use agstui_driving_core::{
    DriveEvent,
    transcript_paging::{PagingFailure, TranscriptPagingEvent as Event},
};
use agstui_projection::{HistoryScope, PageSelectorKind, SessionProjection, WindowDelta};
use serde_json::json;
use std::sync::Arc;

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
        state.selection.reset_choices();
        state.transcript_reads = Default::default();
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

    fn begin_page(
        &self,
        id: &str,
        query: PageQuery,
        reads: &Arc<tokio::sync::Mutex<()>>,
        queued_scope: Option<HistoryScope>,
    ) -> Result<(PageJob, PageStep), Response> {
        let mut state = self.lock();
        let target = state
            .focused
            .as_ref()
            .filter(|t| t.session_id == id)
            .cloned()
            .ok_or_else(|| refusal(409, "session is not focused"))?;
        if !Arc::ptr_eq(reads, &state.transcript_reads) {
            return Err(page_failure(PagingFailure::SessionChanged));
        }
        if let Some(a) = state.attachment.as_mut() {
            if a.target != target || a.projection.revoked() {
                return Err(page_failure(PagingFailure::AttachmentRevoked));
            }
            if let PageQuery::Cursor { token, limit } = query {
                let mut job = PageJob::new(PageGoal::Newest);
                // A scroll queued on the outgoing transcript has no more rows.
                // Never let it prepend from the replacement or fail the new view.
                if (a.replace_history && a.cursors.edge(&token).is_none())
                    || (queued_scope.is_some()
                        && queued_scope != a.projection.as_of().map(HistoryScope::from))
                {
                    return Ok((job, PageStep::Ready(a.live_tail_page())));
                }
                let step = job.answer_edge(a, &token, limit)?;
                return Ok((job, step));
            }
            let mut job = PageJob::new(PageGoal::Newest);
            if let Some(reason) = &a.unavailable_reason {
                let page = a.unavailable_page(reason);
                return Ok((job, PageStep::Ready(page)));
            }
            let jump_published =
                std::mem::take(&mut a.jump_published) && !a.projection.needs_fresh_cut();
            let step = if !jump_published {
                job.start_newest()?;
                a.started_live_messages.clear();
                let request = a.projection.refresh_newest();
                PageStep::Read(a.send_page(request, PagePurpose::Transcript))
            } else {
                job.next_step(a)?
            };
            return Ok((job, step));
        }
        if matches!(query, PageQuery::Cursor { .. }) {
            return Err(page_failure(PagingFailure::SessionChanged));
        }
        state.generation = state
            .generation
            .checked_add(1)
            .ok_or_else(|| page_failure(PagingFailure::InvalidPage))?;
        let mut job = PageJob::new(PageGoal::Newest);
        job.start_newest()?;
        let (projection, ticket, args) =
            SessionProjection::open(target.clone(), state.generation, self.limits)
                .map_err(|_| page_failure(PagingFailure::InvalidPage))?;
        let mut attachment = Attachment::new(target.clone(), projection, self.clock.now_unix_ms());
        if let Some(turns) = state.detached_models.remove(&target) {
            attachment.labels.turns = turns;
        }
        attachment.fork_row = state
            .forks
            .get(&target)
            .map(|origin| origin.row(attachment.opened_at_ms));
        let request = attachment.send_page((ticket, args), PagePurpose::Transcript);
        state.attachment = Some(attachment);
        // Show existing history without waiting on the model picker. An
        // unprobed Codex session may have no Router log to follow.
        if state.action_block(&target).is_none() && !state.selection.awaiting_codex(&target) {
            self.attached.send_replace(Some((state.generation, target)));
        }
        Ok((job, PageStep::Read(request)))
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
                // A detached reader must never acquire the next session's pin.
                let (reads, queued_scope) = {
                    let state = self.lock();
                    if !state
                        .focused
                        .as_ref()
                        .is_some_and(|target| target.session_id == id)
                    {
                        return Err(refusal(409, "session is not focused"));
                    }
                    let scope = state
                        .attachment
                        .as_ref()
                        .and_then(|a| a.projection.as_of())
                        .map(HistoryScope::from);
                    (state.transcript_reads.clone(), scope)
                };
                let _reader = reads.lock().await;
                if !Arc::ptr_eq(&reads, &self.lock().transcript_reads) {
                    return Err(page_failure(PagingFailure::SessionChanged));
                }
                if let PageQuery::Oldest { limit } = query
                    && let Some(reply) = self.first_page(id, limit).await
                {
                    return reply;
                }
                let (job, step) = self.begin_page(id, query, &reads, queued_scope)?;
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
                return Err(self.failed(Event::Superseded));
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
                return Err(self.failed(Event::Superseded));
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
                .ok_or_else(|| self.failed(Event::Superseded))?;
            if a.target != target || a.projection.revoked() {
                return Err(page_failure(PagingFailure::AttachmentRevoked));
            }
            let reply = match answer {
                Ok(reply) => reply,
                Err(err) => {
                    let cause = crate::follow_recovery::loss_cause(&err);
                    let error = err.to_string();
                    let failed = a.projection.fail_in_flight(pending.ticket.clone(), error);
                    if matches!(failed, WindowDelta::IgnoredStale) {
                        return Err(self.failed(Event::Superseded));
                    }
                    let failure = self.failed(Event::TransportFailed);
                    if a.projection.as_of().is_some() || !matches!(self.goal, PageGoal::Newest) {
                        return Err(failure);
                    }
                    if archived {
                        let reason =
                            agstui_projection::router_reason_words::ARCHIVED_HISTORY_UNAVAILABLE;
                        a.unavailable_reason = Some(reason.into());
                        return Ok(a.unavailable_page(reason));
                    }
                    if codex_disconnected {
                        // The composer already explains why driving is unavailable.
                        transport.attached.send_replace(None);
                        return Ok(a.live_tail_page());
                    }
                    a.unavailable_reason = Some(crate::READ_FAILED.into());
                    let response = a.unavailable_page(crate::READ_FAILED);
                    let lost = !live;
                    if can_follow && transport.attached.borrow().is_none() {
                        transport
                            .attached
                            .send_replace(Some((open_id, target.clone())));
                    }
                    drop(state);
                    if !lost && let Some(cause) = cause {
                        transport.restart_after_loss(&target, cause);
                    } else if !lost {
                        transport.mark_link_down(&target);
                    }
                    return Ok(response);
                }
            };
            let was_blocked = a.projection.newest_too_large();
            let was_trimmed = a.projection.newer_trimmed();
            let needed_fresh_cut = a.projection.needs_fresh_cut();
            let old_scope = a.projection.as_of().map(HistoryScope::from);
            let next = {
                // Only a request for the newest page carries what a fresh cut holds.
                let shown = (pending.ticket.selector_kind != PageSelectorKind::OlderThan
                    && !matches!(self.goal, PageGoal::Newest))
                .then(|| ShownMessages::of(a));
                match a.publish_page(&pending.ticket, reply) {
                    Ok(()) => {
                        a.labels.usage = crate::usage_readings::UsageWindow::read(&a.projection);
                        let changed_identity = pending.ticket.selector_kind
                            == PageSelectorKind::Newest
                            && old_scope.is_some()
                            && old_scope != a.projection.as_of().map(HistoryScope::from);
                        if !a.projection.newest_too_large()
                            && (self.replacing_history() || changed_identity)
                        {
                            self.replacement_published(a, &pending.ticket)
                        } else {
                            if let Some(shown) = shown {
                                shown.emit_missed(transport, a);
                            }
                            self.next_step(a)
                        }
                    }
                    Err(refused) => self.refused(a, refused),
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
            let replace_history = a.replace_history;
            let restart_follow =
                (needed_fresh_cut || replace_history) && !a.projection.needs_fresh_cut();
            if can_follow
                && live
                && (restart_follow || transport.attached.borrow().is_none() && next.is_ok())
            {
                // The page replaces messages. Only a fresh observation replays the paused queue.
                transport.attached.send_replace(Some((open_id, target)));
            }
            let named = transport.name_from_history(&mut state);
            drop(state);
            if named
                || blocked_changed
                || replace_history
                || restart_follow
                || was_trimmed != newer_trimmed
            {
                transport.notify_change();
            }
            step = next?;
        }
    }
}

#[cfg(test)]
#[path = "projection_pages_test.rs"]
mod tests;
