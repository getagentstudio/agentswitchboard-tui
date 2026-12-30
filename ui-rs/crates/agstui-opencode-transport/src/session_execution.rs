//! Turns the attached session's observations into OpenCode's execution events, which drive
//! OSC 7501 `working`, `done` and `error` (approvals add `blocked`), and serves the routes
//! OpenCode reads that state back through.
use crate::{
    SwitchboardTransport,
    execution_record::{ExecutionOutcome, ExecutionSignal, ReplayedEnd},
    opencode_route_table::{json_response, refusal},
    opencode_transport::{Reply, Screen},
};
use adapter_api::generated::{
    SessionArchivedData, SessionExecutionFailedData, SessionExecutionInterruptedData,
    SessionExecutionInterruptedDataReason, SessionStructuredError, SessionViewedData,
};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ViewRequest {
    idle: f64,
}

impl SwitchboardTransport {
    /// Applies one signal for the attached session. Call with the screen locked.
    pub(crate) fn track_execution(
        &self,
        state: &mut Screen,
        session: &str,
        signal: ExecutionSignal,
    ) {
        let Some(attachment) = state.attachment.as_mut() else {
            return;
        };
        let replayed = &mut attachment.replayed_end;
        let record = state.chats.entry(attachment.target.clone()).or_default();
        let ended = match signal {
            ExecutionSignal::Unchanged => return,
            ExecutionSignal::Replayed(outcome) => {
                *replayed = Some(ReplayedEnd(outcome));
                return;
            }
            ExecutionSignal::Started => None,
            ExecutionSignal::Ended(outcome) => Some(ExecutionOutcome::of_turn(outcome.as_ref())),
            ExecutionSignal::LinkLost => {
                *replayed = None;
                record.lose_link();
                return;
            }
            ExecutionSignal::SnapshotSettled { running } => {
                let replayed = replayed.take();
                if running {
                    None
                } else if let Some(ReplayedEnd(end)) = replayed {
                    Some(ExecutionOutcome::of_turn(end.as_ref()))
                } else {
                    // A cut with no open turn cannot tell us how it ended.
                    record.lose_link();
                    record.idle();
                    return;
                }
            }
        };
        match ended {
            None => {
                if record.closed() || record.archived() {
                    record.lose_link();
                    return;
                }
                let Some(turn) = attachment.projection.running_turn_id() else {
                    return;
                };
                state
                    .selection
                    .stopped_request
                    .take_if(|target| *target == attachment.target);
                if record.start(turn) {
                    let data = SessionArchivedData {
                        session_id: session.into(),
                    };
                    self.emit("session.execution.started", json!(data));
                }
            }
            Some(outcome) => {
                let event = Self::execution_end_event(session, &outcome);
                if record.finish(outcome, self.clock.now_unix_ms()) {
                    self.emit(event.0, event.1);
                }
            }
        }
    }

    fn execution_end_event(session: &str, outcome: &ExecutionOutcome) -> (&'static str, Value) {
        match outcome {
            ExecutionOutcome::Succeeded => (
                "session.execution.succeeded",
                json!(SessionArchivedData {
                    session_id: session.into()
                }),
            ),
            ExecutionOutcome::Failed { message } => (
                "session.execution.failed",
                json!(SessionExecutionFailedData {
                    session_id: session.into(),
                    error: SessionStructuredError {
                        r#type: "unknown".into(),
                        message: (*message).into(),
                        ..Default::default()
                    },
                }),
            ),
            ExecutionOutcome::Interrupted => (
                "session.execution.interrupted",
                json!(SessionExecutionInterruptedData {
                    session_id: session.into(),
                    reason: SessionExecutionInterruptedDataReason::User,
                }),
            ),
        }
    }

    /// Stop OpenCode's activity indicator without publishing an execution outcome.
    /// Returns true when the store must sync a transition to idle.
    pub fn clear_lost_activity(&self, data: &opencode_store::Data) -> bool {
        use opencode_store::SessionStatus;
        let id = {
            let mut state = self.lock();
            let Some(a) = state.attachment.as_ref() else {
                return false;
            };
            let inactive = state.is_closed(&a.target) || state.is_archived(&a.target);
            let lost = matches!(
                state.connection,
                agstui_driving_core::ChatConnection::Lost { .. }
            ) || a.projection.observation_lost();
            let idle = a.projection.snapshot_received() && a.projection.running_turn_id().is_none();
            if !(inactive || lost || idle) {
                return false;
            }
            let target = a.target.clone();
            // Close can detach the follow before the turn ending arrives. Retain
            // the turn identity for a later real ending without showing it as busy.
            if inactive && let Some(chat) = state.chats.get_mut(&target) {
                chat.lose_link();
            }
            target.session_id
        };
        let session = id.into();
        let was_busy = data.read(|state| state.status(&session) != SessionStatus::Idle);
        data.set_status(&session, SessionStatus::Idle);
        was_busy
    }

    /// `GET /api/session/active`: the sessions this terminal last saw running.
    pub(crate) fn active_sessions(&self) -> Reply {
        let state = self.lock();
        let active: serde_json::Map<String, Value> = state
            .chats
            .iter()
            .filter(|(_, chat)| chat.running() && !chat.closed() && !chat.archived())
            .map(|(target, _)| (target.session_id.clone(), json!({"type":"busy"})))
            .collect();
        Ok(json_response(200, json!({"data":active})))
    }

    /// `POST /api/session/:id/view`: OpenCode acknowledges the result it showed a focused user.
    pub(crate) fn view_session(&self, id: &str, body: &[u8]) -> Reply {
        let ViewRequest { idle } =
            serde_json::from_slice(body).map_err(|_| refusal(400, "invalid view"))?;
        if !idle.is_finite() || idle < 0.0 {
            return Err(refusal(400, "invalid view"));
        }
        let acknowledged = {
            let mut state = self.lock();
            let target = state.focused.clone().filter(|t| t.session_id == id);
            target
                .and_then(|target| state.chats.get_mut(&target))
                .and_then(|record| record.acknowledge(idle))
        };
        if let Some(idle) = acknowledged {
            let data = SessionViewedData {
                session_id: id.into(),
                idle,
            };
            self.emit("session.viewed", json!(data));
        }
        Ok(json_response(204, Value::Null))
    }
}

#[cfg(test)]
#[path = "session_execution_test.rs"]
mod tests;

impl SwitchboardTransport {
    pub fn restore_store(&self, data: &opencode_store::Data, id: &str, running: bool) {
        use opencode_store::SessionStatus;
        let session = id.into();
        // The public sync methods join completed reads until invalidated.
        // Only invalidate the local store. The transport keeps following.
        data.set_online(false);
        data.set_online(true);
        data.set_status(
            &session,
            if running {
                SessionStatus::Running
            } else {
                SessionStatus::Idle
            },
        );
        let location = data.read(|state| state.default_location().clone());
        drop(data.pending_sync(&session));
        drop(data.form_sync(&location));
    }
}

pub(crate) fn describe(chat: &agstui_projection::ChatState, info: &mut Value) {
    if let agstui_projection::ChatTurn::Ended {
        outcome,
        idle_at_ms,
    } = chat.turn()
    {
        info["outcome"] = json!(outcome.wire_name());
        if let Some(time) = info.get_mut("time").and_then(Value::as_object_mut) {
            time.insert("idle".into(), json!(idle_at_ms));
        }
    }
    if let Some(viewed) = chat.viewed()
        && let Some(time) = info.get_mut("time").and_then(Value::as_object_mut)
    {
        time.insert("viewed".into(), json!(viewed));
    }
}
