use crate::{
    SwitchboardTransport,
    opencode_route_table::{MessageRoute, json_response, refusal},
    opencode_transport::{Attachment, Reply, Screen},
    page_cursors::PageQuery,
    page_in_flight::PagePurpose,
    page_steps::{PageGoal, PageJob, PageStep, retired_pin},
    transcript_rows::{message_row, transcript_rows},
};
use adapter_api::{error::TaggedError, generated::MessageNotFoundError, transport::Response};
use agstui_driving_core::DriveEvent;
use agstui_projection::{PageSelectorKind, ProjectedMessage, SessionProjection, WindowDelta};
use serde_json::{Value, json};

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

impl Attachment {
    pub(crate) fn mark_unavailable(&mut self, error: &str) {
        let clean = agstui_projection::SanitizedText::sanitize(error);
        let detail = clean
            .as_str()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let lower = detail.to_ascii_lowercase();
        let reason = if self.target.endpoint.endpoint_id == "codex-local"
            && ["notfound", "not found", "unavailable", "404"]
                .iter()
                .any(|part| lower.contains(part))
        {
            "Codex native sessions are not yet bridged to Switchboard live transcripts (use Claude sessions in agstui for now)".to_owned()
        } else {
            format!("Live transcript unavailable: {detail}")
                .chars()
                .take(240)
                .collect()
        };
        self.unavailable_reason = Some(reason);
    }

    /// Rows newest first, with the turn markers OpenCode needs between kept turns.
    pub(crate) fn rows(&self, keep: impl Fn(usize, &ProjectedMessage) -> bool) -> Vec<Value> {
        let settled =
            !self.projection.newer_trimmed() && self.projection.running_turn_id().is_none();
        transcript_rows(self.projection.messages(), self.opened_at_ms, settled, keep)
    }

    fn unavailable_page(&self, reason: &str) -> Response {
        let mut rows = self.rows(|_, _| true);
        let created = self.opened_at_ms;
        rows.insert(0, json!({"type":"system", "id":"switchboard:unavailable", "description":reason, "text":reason, "time":{"created":created}}));
        json_response(
            200,
            json!({"data":rows,"cursor":{"next":null,"previous":null},"newerTrimmed":false}),
        )
    }
}

impl SwitchboardTransport {
    pub(crate) fn detach_locked(&self, state: &mut Screen) {
        state.focus_revision = Default::default();
        if let Some(a) = state.attachment.take() {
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

    fn begin_page(&self, id: &str, query: PageQuery) -> Result<(PageJob, PageStep), Response> {
        let mut state = self.lock();
        let target = state
            .focused
            .as_ref()
            .filter(|t| t.session_id == id)
            .cloned()
            .ok_or_else(|| refusal(409, "session is not focused"))?;
        if let Some(a) = state.attachment.as_mut() {
            if a.target != target || a.projection.revoked() {
                return Err(refusal(403, "attachment unavailable"));
            }
            let goal = match query {
                PageQuery::Cursor { token, limit } => {
                    let mut job = PageJob::new(PageGoal::Newest);
                    let step = a.page_from_edge(&token, limit, &mut job)?;
                    return Ok((job, step));
                }
                PageQuery::Oldest { limit } if a.projection.as_of().is_some() => {
                    a.abandon_page();
                    PageGoal::Oldest { limit }
                }
                PageQuery::Newest | PageQuery::Oldest { .. } => PageGoal::Newest,
            };
            let mut job = PageJob::new(goal);
            if let Some(reason) = &a.unavailable_reason {
                let page = a.unavailable_page(reason);
                return Ok((job, PageStep::Ready(page)));
            }
            let jump_published =
                std::mem::take(&mut a.jump_published) && !a.projection.needs_fresh_cut();
            let step = if matches!(job.goal, PageGoal::Newest) && !jump_published {
                a.started_live_messages.clear();
                let request = a.projection.refresh_newest();
                PageStep::Read(a.send_page(request, PagePurpose::Transcript))
            } else {
                a.next_step(&mut job)?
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
        let request = attachment.send_page((ticket, args), PagePurpose::Transcript);
        state.attachment = Some(attachment);
        self.attached.send_replace(Some((state.generation, target)));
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
            .find(|message| message.stable_id == message_id)
            .and_then(|message| message_row(message, attachment.opened_at_ms))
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
                let (job, step) = self.begin_page(id, query)?;
                self.finish_page(job, step).await
            }
        }
    }

    pub(crate) async fn finish_page(&self, mut job: PageJob, mut step: PageStep) -> Reply {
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
            let Some((pending, answer)) = self.exchange_page(request).await else {
                return Err(refusal(
                    409,
                    if shown(&self.lock()) {
                        "superseded page"
                    } else {
                        "session changed"
                    },
                ));
            };
            // Taken after the pending read, which locks the screen itself as it ends.
            let mut state = self.lock();
            if !shown(&state) {
                return Err(refusal(409, "session changed"));
            }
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
                    let error = err.to_string();
                    let failed = a
                        .projection
                        .fail_in_flight(pending.ticket.clone(), error.clone());
                    if matches!(failed, WindowDelta::IgnoredStale) {
                        return Err(refusal(409, "superseded page"));
                    }
                    if a.projection.as_of().is_some() || !matches!(job.goal, PageGoal::Newest) {
                        return Err(refusal(502, "page unavailable"));
                    }
                    a.mark_unavailable(&error);
                    let response =
                        a.unavailable_page(a.unavailable_reason.as_deref().unwrap_or_default());
                    let lost = a.projection.observation_lost();
                    self.attached.send_replace(None);
                    drop(state);
                    if !lost {
                        self.apply_event(open_id, agentstudio_gateway_contract::observation_records::SessionObservation::Ended(
                            agentstudio_gateway_contract::observation_records::EndReason::Lost
                        )).map_err(|_|refusal(502,"invalid attachment"))?;
                    }
                    return Ok(response);
                }
            };
            let was_trimmed = a.projection.newer_trimmed();
            let needed_fresh_cut = a.projection.needs_fresh_cut();
            let next = if let Some(reason) = retired_pin(&pending.ticket, &reply) {
                a.projection.cancel_in_flight(pending.ticket.clone());
                a.fresh_cut(&mut job, &format!("StartAgain {{ reason: {reason:?} }}"))
            } else {
                // Only a request for the newest page carries what a fresh cut holds.
                let shown = (pending.ticket.selector_kind != PageSelectorKind::OlderThan
                    && !matches!(job.goal, PageGoal::Newest))
                .then(|| a.shown_messages());
                match a.publish_page(&pending.ticket, reply) {
                    Ok(()) => {
                        if let Some(shown) = shown {
                            self.emit_missed_messages(a, &shown);
                        }
                        a.next_step(&mut job)
                    }
                    Err(refused) => Err(refused.response()),
                }
            };
            let newer_trimmed = a.projection.newer_trimmed();
            let restart_follow = needed_fresh_cut && !a.projection.needs_fresh_cut();
            if restart_follow {
                // The page replaces messages. Only a fresh observation replays the paused queue.
                self.attached.send_replace(Some((open_id, target)));
            }
            drop(state);
            if restart_follow || was_trimmed != newer_trimmed {
                self.notify_change();
            }
            step = next?;
        }
    }
}

#[cfg(test)]
#[path = "projection_pages_test.rs"]
mod tests;
