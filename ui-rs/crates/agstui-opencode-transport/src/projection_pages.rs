use crate::{
    SearchJump, SwitchboardTransport,
    opencode_route_table::{MessageRoute, json_response, refusal},
    opencode_transport::{Attachment, Reply, Screen},
};
use adapter_api::{error::TaggedError, generated::MessageNotFoundError, transport::Response};
use agentstudio_gateway_contract::session_read_wire::{DecimalPosition, ReadPageArguments};
use agstui_driving_core::{DriveEvent, METADATA_CALL_BUDGET, run_with_budget};
use agstui_projection::{
    OlderEdge, PageTicket, ProjectedItem, ProjectedMessage, ProjectionNotice, SessionProjection,
    WindowDelta,
};
use serde_json::{Value, json};

// OpenCode retains at most CUT_LIMIT edges for a session.
const MAX_CURSORS: usize = 64;
const MAX_RESYNC_STEPS: usize = 8;

// Decode one path segment exactly once. A literal '+' is part of the ID.
fn decode_message_id(segment: &str) -> Option<String> {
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

enum PageRead {
    Gateway {
        request: (PageTicket, ReadPageArguments),
        resume_before: Option<DecimalPosition>,
    },
    Ready(Response),
}

fn remember_cursor<T>(history: &mut std::collections::VecDeque<T>, entry: T) {
    if history.len() == MAX_CURSORS {
        history.pop_front();
    }
    history.push_back(entry);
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

    fn unavailable_page(&self, reason: &str) -> Response {
        let mut rows: Vec<_> = self
            .projection
            .messages()
            .iter()
            .rev()
            .filter_map(message_row)
            .collect();
        rows.insert(0, json!({"type":"system", "id":"switchboard:unavailable", "description":reason, "text":reason, "time":{"created":0}}));
        json_response(
            200,
            json!({"data":rows,"cursor":{"next":null,"previous":null},"newerTrimmed":false}),
        )
    }

    pub(crate) fn clear_page_cursors(&mut self) {
        self.cursor = None;
        self.older_cursors.clear();
        self.newer_cursors.clear();
    }

    fn record_older_edge(&mut self, ticket: &PageTicket) {
        self.cursor = if let OlderEdge::PinnedMore { before, .. } = self.projection.older() {
            let token = format!("{}-{}-{}", ticket.open_id, ticket.epoch, ticket.sequence);
            remember_cursor(&mut self.older_cursors, (token.clone(), *before));
            Some(token)
        } else {
            None
        };
    }

    fn page_response(&mut self, rows: Vec<Value>, cursor: Option<&str>) -> Response {
        let previous = cursor.map(|value| {
            let token = format!("latest-{value}");
            remember_cursor(&mut self.newer_cursors, token.clone());
            token
        });
        json_response(
            200,
            json!({
                "data":rows, "cursor":{"next":self.cursor,"previous":previous},
                "newerTrimmed":self.projection.newer_trimmed()
            }),
        )
    }

    fn read_from_cursor(&mut self, cursor: &str) -> Result<PageRead, Response> {
        if self.newer_cursors.iter().any(|issued| issued == cursor) {
            // A short newer page makes OpenCode request a fresh head.
            return Ok(PageRead::Ready(json_response(
                200,
                json!({
                    "data": [], "cursor": {"next": null, "previous": null},
                    "newerTrimmed": self.projection.newer_trimmed()
                }),
            )));
        }
        if self.cursor.as_deref() == Some(cursor) {
            return self.request_older_page(None);
        }
        // OpenCode can keep a prefix across a head refresh. Only the
        // boundary survives. Every read must use the gateway's current pin.
        let before = self
            .older_cursors
            .iter()
            .find_map(|(issued, before)| (issued == cursor).then_some(*before))
            .ok_or_else(|| refusal(409, "stale cursor"))?;
        let rows: Vec<_> = self
            .projection
            .messages()
            .iter()
            .rev()
            .filter(|m| m.position < before)
            .filter_map(message_row)
            .collect();
        if !rows.is_empty() || matches!(self.projection.older(), OlderEdge::Exhausted) {
            return Ok(PageRead::Ready(self.page_response(rows, Some(cursor))));
        }
        self.request_older_page(Some(before))
    }

    fn request_older_page(
        &mut self,
        resume_before: Option<DecimalPosition>,
    ) -> Result<PageRead, Response> {
        let request = self
            .projection
            .request_older()
            .ok_or_else(|| refusal(409, "no older pin"))?;
        Ok(PageRead::Gateway {
            request,
            resume_before,
        })
    }

    fn published_page(
        &mut self,
        ticket: &PageTicket,
        delta: WindowDelta,
        cursor: Option<&str>,
        resume_before: Option<DecimalPosition>,
        steps: usize,
    ) -> Result<PageRead, Response> {
        let count = match delta {
            WindowDelta::Replaced { .. } => self.projection.messages().len(),
            WindowDelta::PrependedOlder { added_count, .. } => added_count,
            WindowDelta::IgnoredStale => return Err(refusal(409, "superseded page")),
            WindowDelta::Notice(notice) => {
                if matches!(notice, ProjectionNotice::StartAgain { .. }) {
                    self.clear_page_cursors();
                }
                return Err(refusal(409, &format!("{notice:?}")));
            }
        };
        self.record_older_edge(ticket);
        let rows: Vec<_> = self
            .projection
            .messages()
            .iter()
            .take(count)
            .rev()
            .filter(|m| resume_before.is_none_or(|before| m.position < before))
            .filter_map(message_row)
            .collect();
        if resume_before.is_some()
            && rows.is_empty()
            && !matches!(self.projection.older(), OlderEdge::Exhausted)
        {
            if steps >= MAX_RESYNC_STEPS {
                return Err(refusal(409, "stale cursor"));
            }
            return self.request_older_page(resume_before);
        }
        Ok(PageRead::Ready(self.page_response(rows, cursor)))
    }
}

// A cancelled HTTP future also retires its projection ticket.
struct PendingRead<'a> {
    transport: &'a SwitchboardTransport,
    ticket: PageTicket,
}
impl Drop for PendingRead<'_> {
    fn drop(&mut self) {
        if let Some(a) = self.transport.lock().attachment.as_mut() {
            a.projection.cancel_in_flight(self.ticket.clone());
        }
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
    pub fn set_jump(
        &self,
        target: &agentstudio_gateway_contract::session_contract::SessionRef,
        jump: Option<SearchJump>,
    ) -> bool {
        let mut state = self.lock();
        let Some(active) = state
            .attachment
            .as_mut()
            .filter(|a| &a.target == target && !a.projection.revoked())
        else {
            return false;
        };
        active.jump = jump;
        true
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

    fn begin_page(&self, id: &str, cursor: Option<&str>) -> Result<PageRead, Response> {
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
            if let Some(cursor) = cursor {
                return a.read_from_cursor(cursor);
            }
            if let Some(reason) = &a.unavailable_reason {
                return Ok(PageRead::Ready(a.unavailable_page(reason)));
            }
            a.started_live_messages.clear();
            if a.jump.is_some() {
                a.clear_page_cursors();
            }
            let request = match a.jump.take() {
                Some(SearchJump::Around(hit)) => a.projection.request_around(hit),
                Some(SearchJump::NewestThroughHit(hit)) => {
                    a.projection.request_newest_through_hit(hit)
                }
                None => a.projection.refresh_newest(),
            };
            return Ok(PageRead::Gateway {
                request,
                resume_before: None,
            });
        }
        if cursor.is_some() {
            return Err(refusal(409, "stale cursor"));
        }
        state.generation = state
            .generation
            .checked_add(1)
            .ok_or_else(|| refusal(409, "attachment generation exhausted"))?;
        let (projection, ticket, args) =
            SessionProjection::open(target.clone(), state.generation, self.limits)
                .map_err(|_| refusal(409, "invalid attachment"))?;
        state.attachment = Some(Attachment {
            target: target.clone(),
            projection,
            cursor: None,
            newer_cursors: Default::default(),
            older_cursors: Default::default(),
            jump: None,
            started_live_messages: Default::default(),
            unavailable_reason: None,
        });
        self.attached.send_replace(Some((state.generation, target)));
        Ok(PageRead::Gateway {
            request: (ticket, args),
            resume_before: None,
        })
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
            decode_message_id(message_id).ok_or_else(|| refusal(400, "invalid message ID"))?;
        let Some(row) = attachment
            .projection
            .messages()
            .iter()
            .find(|message| message.stable_id == message_id)
            .and_then(message_row)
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

    pub(crate) async fn page(&self, route: MessageRoute<'_>, cursor: Option<&str>) -> Reply {
        let id = match route {
            MessageRoute::Message(id, message_id) => return self.message(id, message_id),
            MessageRoute::Page(id) => id,
        };
        let mut read = self.begin_page(id, cursor)?;
        let mut steps = 0;
        loop {
            let ((ticket, args), resume_before) = match read {
                PageRead::Ready(response) => return Ok(response),
                PageRead::Gateway {
                    request,
                    resume_before,
                } => (request, resume_before),
            };
            steps += 1;
            let target = args.target.clone();
            let pending = PendingRead {
                transport: self,
                ticket,
            };
            let answer = run_with_budget(
                self.clock.as_ref(),
                METADATA_CALL_BUDGET,
                self.backend.read_page(args),
            )
            .await;
            let mut state = self.lock();
            if state.focused.as_ref() != Some(&target) || state.generation != pending.ticket.open_id
            {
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
                    if a.projection.as_of().is_some() || cursor.is_some() {
                        return Err(refusal(502, "page unavailable"));
                    }
                    a.mark_unavailable(&error);
                    let response =
                        a.unavailable_page(a.unavailable_reason.as_deref().unwrap_or_default());
                    let lost = a.projection.observation_lost();
                    self.attached.send_replace(None);
                    drop(state);
                    if !lost {
                        self.apply_event(pending.ticket.open_id, agentstudio_gateway_contract::observation_records::SessionObservation::Ended(
                            agentstudio_gateway_contract::observation_records::EndReason::Lost
                        )).map_err(|_|refusal(502,"invalid attachment"))?;
                    }
                    return Ok(response);
                }
            };
            let was_trimmed = a.projection.newer_trimmed();
            let needed_fresh_cut = a.projection.needs_fresh_cut();
            let delta = a
                .projection
                .publish(pending.ticket.clone(), reply)
                .map_err(|_| refusal(502, "invalid page"))?;
            let restart_follow = needed_fresh_cut
                && !a.projection.needs_fresh_cut()
                && matches!(delta, WindowDelta::Replaced { .. });
            let next = a.published_page(&pending.ticket, delta, cursor, resume_before, steps);
            let newer_trimmed = a.projection.newer_trimmed();
            if restart_follow {
                // The page replaces messages. Only a fresh observation replays the paused queue.
                self.attached.send_replace(Some((state.generation, target)));
            }
            drop(state);
            if restart_follow || was_trimmed != newer_trimmed {
                self.notify_change();
            }
            read = next?;
        }
    }
}

fn startup_notice(text: &str) -> bool {
    let text = text.trim();
    text.is_empty()
        || (text.starts_with('{')
            && text.ends_with('}')
            && [
                "\"availableCommands\"",
                "\"configOptions\"",
                "\"currentModeId\"",
                "\"modes\"",
                "\"commands\"",
            ]
            .iter()
            .any(|key| text.contains(key)))
}

pub(crate) fn message_row(message: &ProjectedMessage) -> Option<Value> {
    let mut text = Vec::new();
    let mut assistant = false;
    let mut user = false;
    for item in &message.items {
        let line = match item {
            ProjectedItem::UserMessage { text, .. } => {
                user = true;
                text.text.as_str().to_owned()
            }
            ProjectedItem::AssistantMessage { text, .. }
            | ProjectedItem::AssistantThinking { text, .. } => {
                assistant = true;
                text.text.as_str().to_owned()
            }
            ProjectedItem::ToolCall(call) => {
                assistant = true;
                call.title
                    .as_ref()
                    .or(call.source_name.as_ref())
                    .map_or("Tool call", |v| v.text.as_str())
                    .to_owned()
            }
            ProjectedItem::Plan { entries, .. } => entries
                .iter()
                .map(|p| p.text.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            ProjectedItem::SessionNotice { text, .. }
            | ProjectedItem::SettingChange { text, .. } => {
                if startup_notice(text.as_str()) {
                    continue;
                }
                text.as_str().to_owned()
            }
            ProjectedItem::OversizedNotice { full_bytes, .. } => {
                format!("Oversized message ({full_bytes} bytes)")
            }
            ProjectedItem::Unsupported { source_kind, .. } => {
                format!("Unsupported item ({})", source_kind.as_str())
            }
            ProjectedItem::Usage { .. } => continue,
        };
        text.push(line);
    }
    if text.is_empty() {
        return None;
    }
    let body = text.join("\n");
    Some(if assistant {
        // OpenCode re-fetches every unfinished answer when rejoining the tail.
        json!({
            "id":message.stable_id, "type":"assistant", "agent":"switchboard",
            "model":{"id":"gateway","providerID":"switchboard"},
            "time":{"created":0,"completed":0}, "content":[{"type":"text","text":body}]
        })
    } else if user {
        json!({"id":message.stable_id,"type":"user","time":{"created":0},"text":body})
    } else {
        let summary: String = body
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())?
            .chars()
            .take(240)
            .collect();
        json!({"id":message.stable_id,"type":"system","time":{"created":0},"text":body,"description":summary})
    })
}
