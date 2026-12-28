use agentstudio_gateway_contract::observation_records::{EndReason, TurnOutcome};
pub(crate) use agstui_projection::ExecutionOutcome;
use agstui_projection::ObservationDelta;
/// How the newest turn replayed before a snapshot ended, when one ended there.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReplayedEnd(pub(crate) Option<TurnOutcome>);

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
