use crate::{
    SwitchboardTransport,
    approval_reads::{ApprovalBaseline, ApprovalTrigger},
    assistant_content::{LivePart, live_part},
    execution_record::ExecutionSignal,
};
use adapter_api::transport::Response;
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
    labels: &crate::answer_labels::AnswerLabels,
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
        labels.message_row(message, fallback_ms)?,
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
        let (receiver, pending) = self.subscribe_start();
        let opening = stream::iter(
            std::iter::once(hello)
                .chain(pending.into_iter().flatten())
                .map(Ok),
        );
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
                            rx=rx.resubscribe();
                            transport.store_lagged();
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
            body: Box::pin(opening.chain(events)),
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
                let ready_revision = self.live_revision();
                let Some(retrying) = self.may_follow(generation, &target) else {
                    break;
                };
                tokio::select! {
                    biased;
                    _ = updates.changed() => {
                        next = updates.borrow_and_update().clone();
                        pause = 1;
                        continue;
                    }
                    _ = self.observe_session(generation, target.clone(), retrying) => {},
                };
                let Some(lost) = self.may_follow(generation, &target) else {
                    break;
                };
                if !matches!(
                    self.connection(),
                    agstui_driving_core::ChatConnection::Lost { .. }
                ) {
                    self.apply_event(generation, Event::Ended(EndReason::Lost))?;
                }
                if !retrying || !lost || self.live_revision() != ready_revision {
                    pause = 1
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
    async fn observe_session(
        &self,
        generation: u64,
        target: SessionRef,
        retrying: bool,
    ) -> Result<(), String> {
        let mut stream = run_with_budget(
            self.clock.as_ref(),
            METADATA_CALL_BUDGET,
            self.backend.observe(target.clone()),
        )
        .await
        .map_err(|e| {
            if crate::follow_recovery::router_down(&e) {
                self.note_router_loss(generation);
            }
            e.to_string()
        })?;

        // The subscription owns this reader. Switching sessions or losing
        // the stream drops its in-flight request along with the follow.
        let wake = std::sync::Arc::new(tokio::sync::Notify::new());
        if retrying {
            self.restore_follow(generation, &target, &mut stream, &wake)
                .await?;
        }
        let reader = self.follow_approvals(generation, &wake);
        tokio::pin!(reader);
        while let Some(item) = tokio::select! {
            biased;
            () = &mut reader => None,
            item = stream.next() => item,
        } {
            match item.map_err(|e| {
                if crate::follow_recovery::router_down(&e) {
                    self.note_router_loss(generation);
                }
                e.to_string()
            })? {
                gap @ Event::Gap { .. } => return self.apply_event(generation, gap),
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
                    return self.apply_event(generation, Event::Ended(EndReason::Completed));
                }
                Event::Ended(reason) => {
                    if !matches!(reason, EndReason::Lost | EndReason::NotAdmitted) {
                        self.apply_event(generation, Event::Ended(EndReason::Lost))?;
                    }
                    return self.apply_event(generation, Event::Ended(reason));
                }
                Event::SnapshotEnd(cursor) => {
                    self.apply_event(generation, Event::SnapshotEnd(cursor))?;
                    let mut state = self.lock();
                    if state.generation == generation
                        && let Some(a) = state.attachment.as_mut()
                    {
                        a.pending_approval_read = None;
                        a.approval_wake = Some(wake.clone());
                        if !a.projection.approvals_fenced() {
                            a.queue_approval_refresh();
                        }
                    }
                }
                observation => {
                    self.apply_event(generation, observation)?;
                    // A gap in the transcript needs a new cut even if the socket is open.
                    // A lagged UI receiver or a trimmed search window does not.
                    if self.with_projection(|p| p.needs_fresh_cut()) == Some(true) {
                        return Err("transcript needs a fresh cut".into());
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn apply_event(&self, generation: u64, observation: Event) -> Result<(), String> {
        let mut state = self.lock();
        if state.generation != generation {
            return Ok(());
        }
        let screen = &mut *state;
        let Some(a) = screen.attachment.as_mut() else {
            return Ok(());
        };
        if matches!(
            observation,
            Event::Ended(EndReason::Lost) | Event::Gap { .. }
        ) {
            screen.connection.lose(
                self.clock.now_unix_ms(),
                agstui_driving_core::LossCause::Link,
            );
            screen.focus_revision = Default::default();
            a.approval_wake = None;
            a.pending_approval_read = None;
            a.approval_slow = false;
            a.abandon_page();
        }
        let settings_hint = matches!(&observation,Event::Live{record,..} if matches!(&record.event,TranscriptEvent::SessionItem{item}
            if serde_json::from_str::<ItemAddress>(item.as_str()).is_ok_and(|address|address.body.kind=="session" && address.body.body.is_some_and(|body|body.kind=="settingChange"))));
        let changed_message = matches!(&observation,Event::Live{record,..} if matches!(record.event,TranscriptEvent::SessionItem{..}));
        if changed_message && a.projection.in_flight().is_some() {
            a.live_during_page = true;
        }
        let refresh_refused = changed_message
            && a.projection.newest_too_large()
            && a.projection.in_flight().is_none();
        if refresh_refused {
            a.replace_history = true;
        }
        let first_page_change = a.change_first_page(&observation);
        let was_stale = a.projection.needs_fresh_cut();
        let fallback_ms = a.opened_at_ms;
        let live = matches!(observation, Event::Live { .. });
        let baseline = matches!(&observation, Event::History { record,.. }|Event::Live { record,.. } if matches!(record.event, TranscriptEvent::TurnBaseline {..}));
        if baseline && live {
            a.queue_approval_refresh();
        }
        let projection = &mut a.projection;
        let prior_row =
            prior_message_row(&a.labels, projection.messages(), &observation, fallback_ms);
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
        if !projection.revoked()
            && (baseline
                || matches!(
                    delta,
                    ObservationDelta::RunningTurnChanged { .. }
                        | ObservationDelta::SnapshotEnded { .. }
                        | ObservationDelta::StreamEnded { .. }
                        | ObservationDelta::NeedsFreshCut { .. }
                ))
        {
            self.update_tool_activity(a, screen.connection);
        } else if projection.revoked() {
            a.labels.pending_rows.take();
            screen
                .recovery
                .recent
                .retain(|check| check.args.target != a.target);
            if screen.recovery.worker {
                screen.recovery.changed.notify_one();
            }
        }
        let projection = &a.projection;
        let signal = if baseline && projection.running_turn_id().is_none() {
            ExecutionSignal::Unchanged
        } else {
            ExecutionSignal::of(&delta, live, projection.running_turn_id().is_some())
        };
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
            if !baseline && let Some(turn) = projection.running_turn_id() {
                let caps = screen
                    .selection
                    .current
                    .as_ref()
                    .filter(|(target, _)| target == &a.target)
                    .map(|(_, caps)| caps);
                a.labels.observe_start(turn, caps);
            }
            Some(a.target.clone())
        } else if settings_hint && !projection.revoked() {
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
                &a.labels,
                &change.message,
                Some(&change.previous),
                false,
                fallback_ms,
            );
        }
        let item_applied = matches!(delta, ObservationDelta::ItemApplied { .. });
        match delta {
            ObservationDelta::QueueChanged => {}
            ObservationDelta::ApprovalsChanged => {
                if live && let Some(wake) = &a.approval_wake {
                    // The mutex also covers manual and form reads. Never wait for
                    // it here: a reply that lands after this hint is ambiguous.
                    let idle = a.pending_approval_read.is_none()
                        && self.approval_refresh.try_lock().is_ok();
                    let before = ApprovalBaseline::at_hint(screen.core.approvals(&a.target), idle);
                    a.pending_approval_read = Some(ApprovalTrigger::Hint(before));
                    wake.notify_one();
                }
            }
            ObservationDelta::TitleChanged => {
                let title = projection
                    .title()
                    .map(agstui_projection::SanitizedText::sanitize);
                let target = a.target.clone();
                if let Some(safe) = title {
                    self.learn_name(
                        &mut state,
                        &target,
                        crate::session_names::NameSource::Reported(safe.as_str()),
                    );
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
                        &a.labels,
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
                                self.start_step(id, row, &a.labels);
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
        let named = item_applied && self.name_from_history(&mut state);
        if state.connection.live() || matches!(signal, ExecutionSignal::LinkLost) {
            self.track_execution(&mut state, &session_id, signal);
        }
        let refresh = refresh.map(|target| (target, state.selection.choices_read.clone()));
        drop(state);
        if let Some((target, gate)) = refresh
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let owner = self.clone();
            runtime.spawn(async move {
                owner.read_choices(target, false, gate).await;
            });
        }
        if controls_changed || named || refresh_refused {
            self.notify_change();
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "observation_retry_test.rs"]
mod retry_tests;

#[cfg(test)]
#[path = "refused_page_test.rs"]
mod refused_page_tests;

#[cfg(test)]
#[path = "return_history_test.rs"]
mod return_history;
