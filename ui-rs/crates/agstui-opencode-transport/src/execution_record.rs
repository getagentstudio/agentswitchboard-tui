//! One session's execution as OpenCode's OSC 7501 program status reads it from `SessionInfo`:
//! whether a turn runs, how the last observed turn ended and which end the user has seen.
use agentstudio_gateway_contract::observation_records::{
    EndReason, StopReason, TurnLostReason, TurnOutcome,
};
use agstui_projection::ObservationDelta;
use serde_json::{Value, json};

/// How a session's last observed turn ended, as OpenCode's `SessionInfo.outcome`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ExecutionOutcome {
    Succeeded,
    Failed {
        message: &'static str,
    },
    /// Stopped by the user.
    Interrupted,
}

impl ExecutionOutcome {
    /// A turn that ends without a reported outcome (`TurnActivity::Ended`) completed normally.
    pub(crate) fn of_turn(outcome: Option<&TurnOutcome>) -> Self {
        match outcome {
            Some(TurnOutcome::Ended {
                stop_reason: StopReason::Cancelled,
                ..
            }) => Self::Interrupted,
            Some(TurnOutcome::Ended {
                stop_reason: StopReason::Refusal,
                ..
            }) => Self::Failed {
                message: "The provider refused the turn",
            },
            Some(TurnOutcome::Lost { reason }) => Self::Failed {
                message: match reason {
                    TurnLostReason::ProviderRetired => "The provider stopped before the turn ended",
                    TurnLostReason::ProviderTurnFailed => "The provider reported the turn failed",
                    TurnLostReason::EndNotObservable => "The turn's end could not be observed",
                },
            },
            Some(TurnOutcome::Ended { .. }) | None => Self::Succeeded,
        }
    }

    fn wire_name(&self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed { .. } => "failed",
            Self::Interrupted => "interrupted",
        }
    }
}

/// How the newest turn replayed before a snapshot ended, when one ended there.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReplayedEnd(pub(crate) Option<TurnOutcome>);

#[derive(Clone, Debug, Eq, PartialEq)]
struct EndedTurn {
    outcome: ExecutionOutcome,
    idle_at_ms: u64,
}

/// Kept after detaching, so a background tab shows its last known state until the session
/// is observed again.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct SessionExecution {
    running: bool,
    unobserved: bool,
    last_end: Option<EndedTurn>,
    viewed_at_ms: Option<u64>,
}

impl SessionExecution {
    pub(crate) fn running(&self) -> bool {
        self.running && !self.unobserved
    }

    pub(crate) fn lose_link(&mut self) {
        self.unobserved = self.running;
    }

    /// Marks a turn running. `false` when one already was.
    pub(crate) fn start(&mut self) -> bool {
        let known = self.running();
        self.running = true;
        self.unobserved = false;
        !known
    }

    /// Ends the running turn at `now_ms`. `false` when none was running.
    pub(crate) fn finish(&mut self, outcome: ExecutionOutcome, now_ms: u64) -> bool {
        if !std::mem::replace(&mut self.running, false) {
            return false;
        }
        self.unobserved = false;
        // OpenCode shows a result unread while `idle > viewed`. Keep that order even when two
        // ends share a clock reading.
        let floor = self
            .viewed_at_ms
            .map_or(1, |viewed| viewed.saturating_add(1));
        self.last_end = Some(EndedTurn {
            outcome,
            idle_at_ms: now_ms.max(floor),
        });
        true
    }

    /// Records that the user saw the result OpenCode reported as `idle`. Returns that
    /// watermark when it newly acknowledges this session's last end.
    pub(crate) fn acknowledge(&mut self, idle: f64) -> Option<f64> {
        let end = self.last_end.as_ref()?;
        // Unix ms stay below 2^53, so the conversion is exact.
        let reported = end.idle_at_ms as f64;
        let unseen = self
            .viewed_at_ms
            .is_none_or(|viewed| viewed < end.idle_at_ms);
        (idle >= reported && unseen).then(|| {
            self.viewed_at_ms = Some(end.idle_at_ms);
            reported
        })
    }

    /// Adds `time.idle`, `time.viewed` and `outcome` to a `SessionInfo` row.
    pub(crate) fn describe(&self, info: &mut Value) {
        let Some(row) = info.as_object_mut() else {
            return;
        };
        if let Some(end) = &self.last_end {
            row.insert("outcome".into(), json!(end.outcome.wire_name()));
        }
        let Some(time) = row.get_mut("time").and_then(Value::as_object_mut) else {
            return;
        };
        if let Some(end) = &self.last_end {
            time.insert("idle".into(), json!(end.idle_at_ms));
        }
        if let Some(viewed) = self.viewed_at_ms {
            time.insert("viewed".into(), json!(viewed));
        }
    }
}
/// What one projection delta means for the session's execution. Only a live record is a
/// transition the user can be told about. History replays what already happened, so it
/// is reconciled once, when the snapshot ends.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum ExecutionSignal {
    Unchanged,
    Started,
    Ended(Option<TurnOutcome>),
    Replayed(Option<TurnOutcome>),
    SnapshotSettled { running: bool },
    LinkLost,
}

impl ExecutionSignal {
    pub(crate) fn of(delta: &ObservationDelta, live: bool, running_after: bool) -> Self {
        match delta {
            ObservationDelta::RunningTurnChanged {
                running_turn_id: Some(_),
                ..
            } if live => Self::Started,
            ObservationDelta::RunningTurnChanged {
                running_turn_id: None,
                ended_outcome,
            } => {
                if live {
                    Self::Ended(ended_outcome.clone())
                } else {
                    Self::Replayed(ended_outcome.clone())
                }
            }
            ObservationDelta::SnapshotEnded { .. } => Self::SnapshotSettled {
                running: running_after,
            },
            ObservationDelta::StreamEnded {
                reason: EndReason::Lost,
                ..
            } => Self::LinkLost,
            _ => Self::Unchanged,
        }
    }
}
