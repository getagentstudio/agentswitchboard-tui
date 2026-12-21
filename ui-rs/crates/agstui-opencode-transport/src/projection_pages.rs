use crate::{
    SearchJump, SwitchboardTransport,
    opencode_route_table::{json_response, refusal},
    opencode_transport::{Attachment, Reply, Screen},
};
use adapter_api::transport::Response;
use agentstudio_gateway_contract::session_read_wire::ReadPageArguments;
use agstui_driving_core::{DriveEvent, METADATA_CALL_BUDGET, run_with_budget};
use agstui_projection::{
    OlderEdge, PageTicket, ProjectedItem, ProjectedMessage, SessionProjection, WindowDelta,
};
use serde_json::{Value, json};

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
    fn begin_page(
        &self,
        id: &str,
        cursor: Option<&str>,
    ) -> Result<(PageTicket, ReadPageArguments), Response> {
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
                if a.cursor.as_deref() != Some(cursor) {
                    return Err(refusal(409, "stale cursor"));
                }
                return a
                    .projection
                    .request_older()
                    .ok_or_else(|| refusal(409, "no older pin"));
            }
            return Ok(match a.jump.take() {
                Some(SearchJump::Around(hit)) => a.projection.request_around(hit),
                Some(SearchJump::NewestThroughHit(hit)) => {
                    a.projection.request_newest_through_hit(hit)
                }
                None => a.projection.refresh_newest(),
            });
        }
        if cursor.is_some() {
            return Err(refusal(409, "missing attachment"));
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
            jump: None,
        });
        self.attached.send_replace(Some((state.generation, target)));
        Ok((ticket, args))
    }
    pub(crate) async fn page(&self, id: &str, cursor: Option<&str>) -> Reply {
        let (ticket, args) = self.begin_page(id, cursor)?;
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
        let a = state
            .attachment
            .as_mut()
            .ok_or_else(|| refusal(409, "detached"))?;
        let reply = answer.map_err(|err| {
            a.projection
                .fail_in_flight(pending.ticket.clone(), err.to_string());
            refusal(502, "page unavailable")
        })?;
        let was_trimmed = a.projection.newer_trimmed();
        let delta = a
            .projection
            .publish(pending.ticket.clone(), reply)
            .map_err(|_| refusal(502, "invalid page"))?;
        let messages = a.projection.messages();
        let count = match delta {
            WindowDelta::Replaced { .. } => messages.len(),
            WindowDelta::PrependedOlder { added_count, .. } => added_count,
            WindowDelta::IgnoredStale => return Err(refusal(409, "superseded page")),
            WindowDelta::Notice(notice) => return Err(refusal(409, &format!("{notice:?}"))),
        };
        a.cursor = matches!(a.projection.older(), OlderEdge::PinnedMore { .. }).then(|| {
            format!(
                "{}-{}-{}",
                pending.ticket.open_id, pending.ticket.epoch, pending.ticket.sequence
            )
        });
        let rows = messages
            .iter()
            .take(count)
            .rev()
            .map(message_row)
            .collect::<Vec<_>>();
        let newer_trimmed = a.projection.newer_trimmed();
        let response = json_response(
            200,
            // OpenCode needs a reverse cut to evict newer pages. Returning to
            // the live tail is an explicit fresh cut via message_latest.
            json!({
                "data":rows,
                "cursor":{"next":a.cursor,"previous":cursor.map(|v|format!("latest-{v}"))},
                "newerTrimmed":newer_trimmed
            }),
        );
        drop(state);
        if was_trimmed != newer_trimmed {
            self.notify_change();
        }
        Ok(response)
    }
}

pub(crate) fn message_row(message: &ProjectedMessage) -> Value {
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
            | ProjectedItem::SettingChange { text, .. } => text.as_str().to_owned(),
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
    let body = text.join("\n");
    if assistant {
        json!({
            "id":message.stable_id, "type":"assistant", "agent":"switchboard",
            "model":{"id":"gateway","providerID":"switchboard"},
            "time":{"created":0}, "content":[{"type":"text","text":body}]
        })
    } else {
        json!({"id":message.stable_id,"type":if user{"user"}else{"system"},"time":{"created":0},"text":body})
    }
}
