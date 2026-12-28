use crate::{
    SwitchboardTransport,
    assistant_content::{LivePart, live_part},
    execution_record::ExecutionSignal,
    transcript_rows::message_row,
};
use adapter_api::{
    generated::{
        SessionMessageAssistantFinish, SessionStepEndedData, SessionTextEndedData,
        SessionTextStartedData, TokenUsageInfo,
    },
    transport::Response,
};
use agentstudio_gateway_contract::{
    observation_records::{Cursor, EndReason, SessionObservation as Event, TranscriptEvent},
    session_contract::SessionRef,
    session_read_wire::DecimalPosition,
};
use agstui_driving_core::{METADATA_CALL_BUDGET, run_with_budget};
use agstui_projection::{MessageIdentity, ObservationDelta, ProjectedMessage};
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::sync::{broadcast::error::RecvError, watch};

pub(crate) const SSE_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);

// Read only the routing fields. SessionProjection owns decoding and validating the item.
#[derive(Deserialize)]
struct ItemAddress {
    id: String,
    order: DecimalPosition,
    body: ItemRole,
}

#[derive(Deserialize)]
struct ItemRole {
    kind: String,
    group: Option<AssistantGroup>,
    body: Option<BodyKind>,
}

#[derive(Deserialize)]
struct AssistantGroup {
    id: String,
}

#[derive(Deserialize)]
struct BodyKind {
    kind: String,
    #[serde(rename = "sourceKind")]
    source: Option<Value>,
}

pub(crate) fn prior_message_row(
    messages: &[ProjectedMessage],
    observation: &Event,
    fallback_ms: u64,
) -> Option<(String, Value)> {
    let (Event::History { record, .. } | Event::Live { record, .. }) = observation else {
        return None;
    };
    let TranscriptEvent::SessionItem { item } = &record.event else {
        return None;
    };
    let address: ItemAddress = serde_json::from_str(item.as_str()).ok()?;
    let existing = messages
        .iter()
        .find(|m| m.items.iter().any(|part| part.item_id() == address.id));
    let message = existing.or_else(|| match address.body.kind.as_str() {
        "assistant" => {
            let group = address.body.group?;
            messages.iter().find(|m| {
                matches!(&m.identity,
                MessageIdentity::AssistantGroup {group_id, ..} if *group_id == group.id)
            })
        }
        // Usage can join the preceding answer without changing its visible content.
        "session"
            if address.body.body.is_some_and(|body| {
                body.kind == "usage"
                    || (body.kind == "other"
                        && body.source.as_ref().and_then(Value::as_str) == Some("usage"))
            }) =>
        {
            messages
                .iter()
                .rfind(|m| m.position < address.order)
                .filter(|m| matches!(m.identity, MessageIdentity::AssistantGroup { .. }))
        }
        _ => None,
    })?;
    Some((
        message.stable_id.clone(),
        message_row(message, fallback_ms)?,
    ))
}

impl SwitchboardTransport {
    fn keepalive_timer(&self) -> agentstudio_link_core::LinkSleep {
        self.clock
            .sleep_until(self.clock.now().after(SSE_KEEPALIVE_INTERVAL))
    }

    pub(crate) fn event_stream(&self) -> Response {
        let hello = self.event("server.connected", json!({}));
        let mut updates = self.attached.subscribe();
        updates.mark_changed();
        let receiver = self.events.subscribe();
        let transport = self.clone();
        // The stream owns the observation future. Multiple listeners share one
        // subscription and the last listener dropping cancels the relay read.
        let producer = Box::pin(async move {
            let _lease = transport.follow.lock().await;
            transport.follow_sessions(updates).await
        });
        let events = stream::try_unfold(
            (receiver, producer, self.clone(), self.keepalive_timer()),
            |(mut rx, mut producer, transport, mut keepalive)| async move {
                let frame = tokio::select! {
                    biased;
                    result = &mut producer => { result?; return Ok(None); }
                    event = rx.recv() => match event {
                        Ok(frame) => frame,
                        // Only this receiver missed events. Keep its observation alive.
                        Err(RecvError::Lagged(skipped)) => {
                            transport.event("switchboard.events.lagged", json!({"skipped": skipped}))
                        }
                        Err(RecvError::Closed) => return Ok(None),
                    },
                    () = &mut keepalive => Bytes::from_static(b": keepalive\n\n"),
                };
                let keepalive = transport.keepalive_timer();
                Ok(Some((frame, (rx, producer, transport, keepalive))))
            },
        );
        Response {
            status: 200,
            headers: vec![("content-type".into(), "text/event-stream".into())],
            body: Box::pin(stream::once(async move { Ok(hello) }).chain(events)),
        }
    }

    async fn follow_sessions(
        &self,
        mut updates: watch::Receiver<Option<(u64, SessionRef)>>,
    ) -> Result<(), String> {
        while updates.changed().await.is_ok() {
            let mut next = updates.borrow_and_update().clone();
            let mut pause = 1;
            while let Some((generation, target)) = next.take() {
                if self.relay_is_closed() {
                    break;
                }
                let result = tokio::select! {
                    _ = updates.changed() => {
                        next = updates.borrow_and_update().clone();
                        pause = 1;
                        continue;
                    }
                    result = self.observe_session(generation, target.clone()) => result,
                };
                let lost = {
                    let state = self.lock();
                    let Some(active) = &state.attachment else {
                        break;
                    };
                    if state.relay_lost.is_some()
                        || state.generation != generation
                        || active.target != target
                        || active.projection.revoked()
                    {
                        break;
                    }
                    active.lost_at_ms.is_some()
                };
                if !lost {
                    if result.is_ok() {
                        break;
                    }
                    self.apply_event(generation, Event::Ended(EndReason::Lost))?;
                    pause = 1;
                }
                let deadline = self.clock.now().after(Duration::from_secs(pause));
                tokio::select! {
                    _ = updates.changed() => {
                        next = updates.borrow_and_update().clone();
                        pause = 1;
                    }
                    () = self.clock.sleep_until(deadline) => {
                        pause = (2 * pause).min(30);
                        next = Some((generation, target));
                    }
                }
            }
        }
        Ok(())
    }
    async fn observe_session(&self, generation: u64, target: SessionRef) -> Result<(), String> {
        let mut stream = run_with_budget(
            self.clock.as_ref(),
            METADATA_CALL_BUDGET,
            self.backend.observe(target),
        )
        .await
        .map_err(|e| e.to_string())?;
        while let Some(item) = stream.next().await {
            match item.map_err(|e| e.to_string())? {
                Event::Result { epoch, records, .. } => {
                    for record in records {
                        self.apply_event(
                            generation,
                            Event::Live {
                                cursor: Cursor {
                                    epoch,
                                    sequence: record.sequence,
                                },
                                record,
                            },
                        )?;
                    }
                    self.apply_event(generation, Event::Ended(EndReason::Completed))?;
                }
                Event::Ended(EndReason::Lost) => {
                    self.apply_event(generation, Event::Ended(EndReason::Lost))?;
                    break;
                }
                observation => self.apply_event(generation, observation)?,
            }
        }
        Ok(())
    }

    pub(crate) fn apply_event(&self, generation: u64, observation: Event) -> Result<(), String> {
        let mut state = self.lock();
        if state.generation != generation {
            return Ok(());
        }
        let Some(a) = state.attachment.as_mut() else {
            return Ok(());
        };
        if matches!(observation, Event::Ended(EndReason::Lost)) {
            a.lost_at_ms.get_or_insert_with(|| self.clock.now_unix_ms());
        } else if matches!(observation, Event::SnapshotEnd(_)) && a.lost_at_ms.take().is_some() {
            a.unavailable_reason = None;
            self.emit(
                "switchboard.observation.restored",
                json!({"sessionID":a.target.session_id}),
            );
        }
        let first_page_change = a.change_first_page(&observation);
        let was_stale = a.projection.needs_fresh_cut();
        let projection = &mut a.projection;
        let fallback_ms = a.opened_at_ms;
        let live = matches!(observation, Event::Live { .. });
        let prior_row = prior_message_row(projection.messages(), &observation, fallback_ms);
        let prior_parts = if matches!(observation, Event::LivePiece { .. }) {
            projection
                .live_parts()
                .map(|p| {
                    (
                        (p.item_id.clone(), p.part_id.clone()),
                        (p.part_revision, p.text.as_str().len()),
                    )
                })
                .collect()
        } else {
            std::collections::HashMap::new()
        };
        let previous_turn = projection.running_turn_id().map(str::to_owned);
        let was_trimmed = projection.newer_trimmed();
        let delta = projection
            .apply_observation(generation, observation)
            .map_err(|e| e.to_string())?;
        if a.projection.revoked() || (!was_stale && a.projection.needs_fresh_cut()) {
            a.forget_first_page();
        }
        a.release_settled_page();
        let projection = &a.projection;
        let signal = ExecutionSignal::of(&delta, live, projection.running_turn_id().is_some());
        let session_id = a.target.session_id.clone();
        if projection.revoked()
            || matches!(
                delta,
                ObservationDelta::StreamEnded {
                    reason: EndReason::StartAgain,
                    ..
                }
            )
        {
            a.cursors.clear();
        }
        let id = &a.target.session_id;
        let projection = &a.projection;
        if matches!(
            delta,
            ObservationDelta::StreamEnded { .. } | ObservationDelta::NeedsFreshCut { .. }
        ) {
            a.started_live_messages.clear();
        }
        // Stream termination can clear the running turn or revoke the session.
        // Text deltas alone do not change the plugin's controls.
        let refresh = if live
            && projection.running_turn_id().is_some()
            && previous_turn.as_deref() != projection.running_turn_id()
        {
            Some(a.target.clone())
        } else {
            None
        };
        let controls_changed = matches!(delta, ObservationDelta::SnapshotEnded { .. })
            || was_trimmed != projection.newer_trimmed()
            || matches!(
                delta,
                ObservationDelta::RunningTurnChanged { .. }
                    | ObservationDelta::StreamEnded { .. }
                    | ObservationDelta::TitleChanged
                    | ObservationDelta::QueueChanged
                    | ObservationDelta::NeedsFreshCut { .. }
            );
        // The live window already tells the store about the messages it holds.
        if let Some(change) = first_page_change
            && !matches!(delta, ObservationDelta::ItemApplied { .. })
        {
            self.emit_message_change(
                id,
                a.agent_name,
                &change.message,
                Some(&change.previous),
                false,
                fallback_ms,
            );
        }
        match delta {
            ObservationDelta::QueueChanged => {}
            ObservationDelta::TitleChanged => {
                let title = projection
                    .title()
                    .map(agstui_projection::SanitizedText::sanitize);
                let target = a.target.clone();
                // A provider replays its own title on later prompts. A rename made here stays.
                if let Some(safe) = title
                    && !state.manual_titles.contains_key(&target)
                {
                    self.emit(
                        "session.renamed",
                        json!({"sessionID":target.session_id,"title":safe.as_str()}),
                    );
                    state.core.apply_confirmed_title(&target, safe.as_str());
                }
            }
            ObservationDelta::ItemApplied {
                usage_only: true, ..
            } => {}
            ObservationDelta::ItemApplied {
                message_stable_id, ..
            } => {
                if let Some(message) = projection
                    .messages()
                    .iter()
                    .find(|m| m.stable_id == message_stable_id)
                {
                    let previous = prior_row
                        .as_ref()
                        .filter(|(stable_id, _)| stable_id == &message_stable_id)
                        .map(|(_, row)| row);
                    let streaming = a.started_live_messages.remove(&message_stable_id);
                    self.emit_message_change(
                        id,
                        a.agent_name,
                        message,
                        previous,
                        streaming,
                        fallback_ms,
                    );
                }
            }
            ObservationDelta::LivePieceUpdated { item_id, part_id } => {
                if let Some(part) = projection
                    .live_parts()
                    .find(|p| p.item_id == item_id && p.part_id == part_id)
                {
                    let start = prior_parts
                        .get(&(item_id.clone(), part_id))
                        .filter(|(rev, _)| *rev == part.part_revision)
                        .map_or(0, |(_, len)| *len);
                    let text = part.text.as_str();
                    let delta = text.get(start..).unwrap_or(text);
                    let projected = projection
                        .messages()
                        .iter()
                        .find(|m| m.items.iter().any(|p| p.item_id() == item_id));
                    if let Some(row) = projected {
                        let message = &row.stable_id;
                        if let Some(place) = live_part(&row.items, &item_id) {
                            if matches!(row.identity, MessageIdentity::AssistantGroup { .. })
                                && a.started_live_messages.insert(message.clone())
                            {
                                self.start_step(id, message, a.agent_name);
                                if let LivePart::Text { ordinal } = place {
                                    self.start_text(id, message, ordinal);
                                }
                            }
                            let (kind, ordinal) = match place {
                                LivePart::Text { ordinal } => ("session.text.delta", ordinal),
                                LivePart::Reasoning { ordinal } => {
                                    ("session.reasoning.delta", ordinal)
                                }
                            };
                            self.emit(
                                kind,
                                json!({
                                    "sessionID":id,"assistantMessageID":message,
                                    "ordinal":ordinal,"delta":delta
                                }),
                            );
                        }
                    } else {
                        // A raw item has no known assistant group yet. Starting it would
                        // leave an orphan row when the saved group arrives.
                        self.emit(
                            "session.text.delta",
                            json!({
                                "sessionID":id,"assistantMessageID":item_id,
                                "ordinal":0,"delta":delta
                            }),
                        );
                    }
                }
            }
            ObservationDelta::RunningTurnChanged {
                running_turn_id, ..
            } => self.emit(
                "switchboard.turn.changed",
                json!({"sessionID":id,"turnID":running_turn_id}),
            ),
            ObservationDelta::NeedsFreshCut { .. } | ObservationDelta::UnseenNewerActivity => {
                self.emit("switchboard.transcript.stale", json!({"sessionID":id}))
            }
            ObservationDelta::StreamEnded { reason, .. } => self.emit(
                "switchboard.observation.ended",
                json!({"sessionID":id,"reason":reason}),
            ),
            ObservationDelta::SnapshotEnded { .. } | ObservationDelta::Ignored => {}
        }
        self.track_execution(&mut state, &session_id, signal);
        drop(state);
        if let Some(target) = refresh
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let owner = self.clone();
            runtime.spawn(async move {
                owner.refresh_turn_choices(target).await;
            });
        }
        if controls_changed {
            self.notify_change();
        }
        Ok(())
    }

    fn start_step(&self, session: &str, id: &str, agent: &str) {
        self.emit(
            "session.step.started",
            json!({
                "sessionID":session, "assistantMessageID":id,
                "agent":agent,"model":crate::transcript_rows::unreported_model(),
                "started":self.clock.now_unix_ms()
            }),
        );
    }

    fn start_text(&self, session: &str, id: &str, ordinal: i64) {
        self.emit(
            "session.text.started",
            json!(SessionTextStartedData {
                session_id: session.into(),
                assistant_message_id: id.into(),
                ordinal,
            }),
        );
    }

    /// OpenCode writes a finished text to the answer's last text part.
    fn finish_last_text(&self, session: &str, id: &str, content: &[Value], started: bool) {
        let texts = content
            .iter()
            .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|part| part.get("text").and_then(Value::as_str));
        let Some((ordinal, text)) = (0..).zip(texts).last() else {
            return;
        };
        if !started {
            self.start_text(session, id, ordinal);
        }
        self.emit(
            "session.text.ended",
            json!(SessionTextEndedData {
                session_id: session.into(),
                assistant_message_id: id.into(),
                ordinal,
                text: text.to_owned(),
                native: None,
            }),
        );
    }

    fn finish_step(&self, session: &str, id: &str) {
        self.emit(
            "session.step.ended",
            json!(SessionStepEndedData {
                session_id: session.into(),
                assistant_message_id: id.into(),
                finish: SessionMessageAssistantFinish::Stop,
                raw_finish: None,
                native: None,
                cost: 0.0,
                tokens: TokenUsageInfo::default(),
                snapshot: None,
                files: None,
            }),
        );
    }

    pub(crate) fn emit_message_change(
        &self,
        session: &str,
        agent: &str,
        message: &ProjectedMessage,
        previous: Option<&Value>,
        streaming: bool,
        fallback_ms: u64,
    ) {
        let Some(row) = message_row(message, fallback_ms) else {
            return;
        };
        if !streaming && previous == Some(&row) {
            return;
        }
        let id = &message.stable_id;
        if let Some(content) = row.get("content").and_then(Value::as_array) {
            if !streaming && previous.is_none() {
                self.start_step(session, id, agent);
            }
            self.finish_last_text(session, id, content, streaming);
            self.finish_step(session, id);
            self.emit(
                "session.message.content.updated",
                json!({
                    "sessionID":session,"messageID":id,"content":content
                }),
            );
        } else if previous.is_none() && row.get("type").and_then(Value::as_str) == Some("system") {
            // An inbox synthetic item can carry the saved notice ID across a reload.
            self.emit("session.inbox.enqueued",json!({
                "sessionID":session,"inboxID":id,
                "item":{"type":"synthetic","delivery":"steer","payload":{"text":row.get("text"),"description":row.get("description")}}
            }));
            self.emit(
                "session.inbox.delivered",
                json!({"sessionID":session,"inboxID":id}),
            );
        } else if previous.is_none() && row.get("type").and_then(Value::as_str) == Some("user") {
            // OpenCode moves a delivered prompt to the tail. Only new prompts belong there.
            self.emit(
                "session.inbox.enqueued",
                json!({
                    "sessionID":session, "inboxID":id,
                    "item":{"type":"user","delivery":"steer","payload":{"text":row.get("text")}}
                }),
            );
            self.emit(
                "session.inbox.delivered",
                json!({"sessionID":session,"inboxID":id}),
            );
        } else {
            self.emit(
                "switchboard.transcript.updated",
                json!({"sessionID":session,"message":row}),
            );
        }
    }
}

#[cfg(test)]
#[path = "observation_retry_test.rs"]
mod retry_tests;
