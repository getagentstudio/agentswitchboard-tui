use crate::{
    SwitchboardTransport,
    approval_reads::{ApprovalBaseline, ApprovalTrigger},
    assistant_content::{LivePart, live_part},
    execution_record::ExecutionSignal,
};
use adapter_api::transport::Response;
use agentstudio_gateway_contract::{
    observation_records::{Cursor, EndReason, SessionObservation as Event, TranscriptEvent},
    session_read_wire::DecimalPosition,
};
use agstui_driving_core::METADATA_CALL_BUDGET;
use agstui_projection::{MessageIdentity, ObservationDelta, ProjectedMessage};
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;

#[path = "session_follow.rs"]
mod session_follow;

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
            Event::Ended(EndReason::Lost | EndReason::NotAdmitted) | Event::Gap { .. }
        ) {
            screen.connection.lose(
                self.clock.now_unix_ms(),
                agstui_driving_core::LossCause::Link,
            );
            screen.focus_revision = Default::default();
            screen.selection.change.take();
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
        let profile_changed = matches!(&observation, Event::Live {record, ..}
            if matches!(&record.event, TranscriptEvent::AccountStateChanged {payload}
                if payload.current_profile_id != projection.current_account_profile_id));
        let previous_turn = projection.running_turn_id().map(str::to_owned);
        let was_trimmed = projection.newer_trimmed();
        let delta = projection
            .apply_observation(generation, observation)
            .map_err(|e| e.to_string())?;
        if a.projection.revoked() || (!was_stale && a.projection.needs_fresh_cut()) {
            a.forget_first_page();
        }
        a.release_settled_page();
        if !matches!(delta, ObservationDelta::LivePieceUpdated { .. }) {
            let usage = crate::usage_readings::UsageWindow::read(&a.projection);
            let prior = std::mem::replace(&mut a.labels.usage, usage);
            if live
                && matches!(
                    delta,
                    ObservationDelta::ItemApplied {
                        usage_only: true,
                        ..
                    }
                )
            {
                if prior.latest_context != a.labels.usage.latest_context {
                    self.emit("model.updated", json!({}));
                    if let Some((_, caps)) = screen
                        .selection
                        .current
                        .as_ref()
                        .filter(|(target, _)| target == &a.target)
                        && let Some(directory) = caps
                            .working_directory
                            .as_deref()
                            .filter(|dir| !dir.is_empty())
                    {
                        let _ =
                            self.events
                                .send(self.event_at("model.updated", json!({}), directory));
                    }
                }
                // OpenCode edits a completed step by message ID. Streaming
                // answers receive their measurements on their actual end.
                for message in a.projection.messages() {
                    if prior.answer(message) != a.labels.usage.answer(message)
                        && !a.started_live_messages.contains(&message.stable_id)
                    {
                        let completed = crate::transcript_rows::shown_time(
                            message.seen_at_ms.map(|span| span.latest),
                            fallback_ms,
                        );
                        self.finish_step(&a.target.session_id, message, &a.labels, completed);
                    }
                }
            }
        }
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
        // The provider can still be cold at submission and turn start.
        // Only a live running-to-idle transition can retire that earlier read.
        use agstui_driving_core::session_choices::{
            ChoicesUnavailableReason as Reason, SessionChoicesState as State,
        };
        let refresh_after_turn = live
            && previous_turn.is_some()
            && matches!(
                delta,
                ObservationDelta::RunningTurnChanged {
                    running_turn_id: None,
                    ..
                }
            )
            && !projection.revoked()
            && screen.connection.live()
            && screen.focused.as_ref() == Some(&a.target)
            && (screen.selection.stale_report()
                || matches!(
                    screen.selection.choices.state(),
                    State::Idle
                        | State::AdmissionPending(_)
                        | State::Unavailable(Reason::Refused | Reason::ReadFailed)
                ));
        let refresh_account = live
            && matches!(delta, ObservationDelta::AccountStateChanged)
            && !projection.revoked()
            && screen.focused.as_ref() == Some(&a.target)
            && (profile_changed || projection.last_account_switch_outcome.is_some());
        if refresh_account
            && profile_changed
            && let Some((_, caps)) = screen
                .selection
                .current
                .as_mut()
                .filter(|(target, _)| target == &a.target)
        {
            // Capabilities carry no profile ID. Retire the old fallback before publishing this event.
            caps.current_account_label = None;
        }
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
        } else if refresh_after_turn || refresh_account || (settings_hint && !projection.revoked())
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
                    | ObservationDelta::AccountStateChanged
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
            ObservationDelta::AccountStateChanged | ObservationDelta::QueueChanged => {}
            ObservationDelta::ApprovalsChanged => {
                if live
                    && let Some(wake) = a.approval_wake.as_ref().and_then(std::sync::Weak::upgrade)
                {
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
        let refresh_metadata = refresh_after_turn || refresh_account;
        if refresh_metadata {
            state.selection.choices_read = Default::default();
        }
        let refresh = refresh.map(|target| (target, state.selection.choices_read.clone()));
        drop(state);
        if let Some((target, gate)) = refresh
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let owner = self.clone();
            runtime.spawn(async move {
                owner.read_choices(target, refresh_metadata, gate).await;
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
#[path = "renewal_history_test.rs"]
mod renewal_history;

#[cfg(test)]
#[path = "return_history_test.rs"]
mod return_history;
