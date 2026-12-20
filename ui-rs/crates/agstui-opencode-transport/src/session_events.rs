use crate::{SwitchboardTransport, projection_pages::message_row};
use adapter_api::transport::Response;
use agentstudio_gateway_contract::{
    observation_records::{Cursor, EndReason, SessionObservation as Event},
    session_contract::SessionRef,
};
use agstui_driving_core::{METADATA_CALL_BUDGET, run_with_budget};
use agstui_projection::ObservationDelta;
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use serde_json::json;
use std::time::Duration;
use tokio::sync::{broadcast::error::RecvError, watch};

pub(crate) const SSE_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);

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
            while let Some((generation, target)) = next {
                tokio::select! {
                    changed = updates.changed() => {
                        changed.map_err(|e| e.to_string())?;
                        next = updates.borrow_and_update().clone();
                    }
                    result = self.observe_session(generation, target.clone()) => {
                        if result.is_err() {
                            self.apply_event(generation, Event::Ended(EndReason::Lost))?;
                        }
                        result?;
                        next = None;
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
                observation => self.apply_event(generation, observation)?,
            }
        }
        Ok(())
    }

    fn apply_event(&self, generation: u64, observation: Event) -> Result<(), String> {
        let mut state = self.lock();
        if state.generation != generation {
            return Ok(());
        }
        let Some(a) = state.attachment.as_mut() else {
            return Ok(());
        };
        let projection = &mut a.projection;
        let prior = if matches!(observation, Event::LivePiece { .. }) {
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
        let was_trimmed = projection.newer_trimmed();
        let delta = projection
            .apply_observation(generation, observation)
            .map_err(|e| e.to_string())?;
        if projection.revoked()
            || matches!(
                delta,
                ObservationDelta::StreamEnded {
                    reason: EndReason::StartAgain,
                    ..
                }
            )
        {
            a.clear_page_cursors();
        }
        let id = &a.target.session_id;
        let projection = &a.projection;
        // Stream termination can clear the running turn or revoke the session.
        // Text deltas alone do not change the plugin's controls.
        let controls_changed = was_trimmed != projection.newer_trimmed()
            || matches!(
                delta,
                ObservationDelta::RunningTurnChanged { .. } | ObservationDelta::StreamEnded { .. }
            );
        match delta {
            ObservationDelta::ItemApplied {
                message_stable_id, ..
            } => {
                if let Some(message) = projection
                    .messages()
                    .iter()
                    .find(|m| m.stable_id == message_stable_id)
                {
                    let row = message_row(message);
                    if let Some(content) = row.get("content") {
                        self.emit(
                            "session.step.started",
                            json!({
                                "sessionID":id, "assistantMessageID":message_stable_id,
                                "agent":row.get("agent"),"model":row.get("model"),
                                "started":self.clock.now_unix_ms()
                            }),
                        );
                        self.emit(
                            "session.message.content.updated",
                            json!({"sessionID":id,"messageID":message_stable_id,"content":content}),
                        );
                    } else if row.get("type").and_then(serde_json::Value::as_str) == Some("user") {
                        self.emit("session.inbox.enqueued",json!({
                            "sessionID":id, "inboxID":message_stable_id,
                            "item":{"type":"user","delivery":"steer","payload":{"text":row.get("text")}}
                        }));
                        self.emit(
                            "session.inbox.delivered",
                            json!({
                                "sessionID":id,"inboxID":message_stable_id
                            }),
                        );
                    } else {
                        self.emit(
                            "switchboard.transcript.updated",
                            json!({"sessionID":id,"message":row}),
                        );
                    }
                }
            }
            ObservationDelta::LivePieceUpdated { item_id, part_id } => {
                if let Some(part) = projection
                    .live_parts()
                    .find(|p| p.item_id == item_id && p.part_id == part_id)
                {
                    let start = prior
                        .get(&(item_id.clone(), part_id))
                        .filter(|(rev, _)| *rev == part.part_revision)
                        .map_or(0, |(_, len)| *len);
                    let text = part.text.as_str();
                    let delta = text.get(start..).unwrap_or(text);
                    let message = projection
                        .messages()
                        .iter()
                        .find(|m| m.items.iter().any(|p| p.item_id() == item_id))
                        .map_or(&item_id, |m| &m.stable_id);
                    self.emit(
                        "session.text.delta",
                        json!({
                            "sessionID":id,"assistantMessageID":message,"ordinal":0,"delta":delta
                        }),
                    );
                }
            }
            ObservationDelta::RunningTurnChanged { running_turn_id } => self.emit(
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
        drop(state);
        if controls_changed {
            self.notify_change();
        }
        Ok(())
    }
}
