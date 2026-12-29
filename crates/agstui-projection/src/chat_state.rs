//! The durable-in-memory facts for one chat, independent of the active transcript window.
use agentstudio_gateway_contract::observation_records::{StopReason, TurnLostReason, TurnOutcome};
use state_machine_core::{
    EventTag, RefusalTag, StateMachine, StateMachineResult, StateTag, Transition, TransitionError,
};
/// How a session's last observed turn ended, as OpenCode's `SessionInfo.outcome`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExecutionOutcome {
    Succeeded,
    Failed {
        message: &'static str,
    },
    /// Stopped by the user.
    Interrupted,
}

impl ExecutionOutcome {
    /// A turn that ends without a reported outcome (`TurnActivity::Ended`) completed normally.
    pub fn of_turn(outcome: Option<&TurnOutcome>) -> Self {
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

    pub fn wire_name(&self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed { .. } => "failed",
            Self::Interrupted => "interrupted",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Availability {
    #[default]
    Unknown,
    Open,
    Closing(String),
    Closed,
    Reopening(String),
    Archived,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ChatTurn {
    #[default]
    Unknown,
    Idle,
    Running(String),
    Unobserved(String),
    Ended {
        outcome: ExecutionOutcome,
        idle_at_ms: u64,
    },
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChatState {
    pub title: crate::ChatTitle,
    availability: Availability,
    turn: ChatTurn,
    viewed_at_ms: Option<u64>,
}
impl ChatState {
    pub fn turn(&self) -> &ChatTurn {
        &self.turn
    }
    pub fn availability(&self) -> &Availability {
        &self.availability
    }
    pub fn viewed(&self) -> Option<u64> {
        self.viewed_at_ms
    }
    pub fn running_turn_id(&self) -> Option<&str> {
        if let ChatTurn::Running(id) = &self.turn {
            Some(id)
        } else {
            None
        }
    }
    pub fn running(&self) -> bool {
        matches!(self.turn, ChatTurn::Running(_))
    }
    pub fn archived(&self) -> bool {
        self.availability == Availability::Archived
    }
    pub fn closed(&self) -> bool {
        matches!(
            self.availability,
            Availability::Closed | Availability::Reopening(_)
        )
    }
    pub fn reopening(&self) -> Option<&str> {
        if let Availability::Reopening(id) = &self.availability {
            Some(id)
        } else {
            None
        }
    }
    pub fn change(&mut self, event: AvailabilityEvent) -> bool {
        let Ok((next, _)) = AvailabilityMachine::transition(&self.availability, event) else {
            return false;
        };
        let changed = next != self.availability;
        self.availability = next;
        changed
    }
    fn observe(&mut self, event: TurnEvent) -> bool {
        let Ok((next, _)) = TurnMachine::transition(&self.turn, event) else {
            return false;
        };
        let changed = next != self.turn;
        self.turn = next;
        changed
    }
    pub fn lose_link(&mut self) {
        self.observe(TurnEvent::Lost);
    }
    pub fn start(&mut self, id: &str) -> bool {
        self.observe(TurnEvent::Start(id.into()))
    }
    pub fn idle(&mut self) {
        self.observe(TurnEvent::Idle);
    }
    pub fn finish(&mut self, outcome: ExecutionOutcome, now_ms: u64) -> bool {
        let floor = self.viewed_at_ms.map_or(1, |at| at.saturating_add(1));
        self.observe(TurnEvent::Finish(outcome, now_ms.max(floor)))
    }
    pub fn acknowledge(&mut self, idle: f64) -> Option<f64> {
        let ChatTurn::Ended { idle_at_ms, .. } = self.turn else {
            return None;
        };
        let reported = idle_at_ms as f64;
        (idle >= reported && self.viewed_at_ms.is_none_or(|t| t < idle_at_ms)).then(|| {
            self.viewed_at_ms = Some(idle_at_ms);
            reported
        })
    }
}
impl StateTag for ChatTurn {
    fn state_tag(&self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Idle => "idle",
            Self::Running(_) => "running",
            Self::Unobserved(_) => "unobserved",
            Self::Ended { .. } => "ended",
        }
    }
    fn is_terminal(&self) -> bool {
        false
    }
}
#[derive(Clone)]
enum TurnEvent {
    Start(String),
    Finish(ExecutionOutcome, u64),
    Lost,
    Idle,
}
impl EventTag for TurnEvent {
    fn event_tag(&self) -> &'static str {
        match self {
            Self::Start(_) => "start",
            Self::Finish(..) => "finish",
            Self::Lost => "lost",
            Self::Idle => "idle",
        }
    }
}
struct TurnMachine;
enum Refused {}
impl RefusalTag for Refused {
    fn refusal_tag(&self) -> &'static str {
        match *self {}
    }
}
impl StateMachine for TurnMachine {
    type State = ChatTurn;
    type Event = TurnEvent;
    type Error = Refused;
    type Effect = ();
    fn transition(state: &ChatTurn, event: TurnEvent) -> StateMachineResult<Self> {
        use ChatTurn::{Ended, Idle, Running, Unknown, Unobserved};
        let next = match (state, event) {
            (_, TurnEvent::Start(id)) => Running(id),
            (Running(_) | Unobserved(_), TurnEvent::Finish(outcome, idle_at_ms)) => Ended {
                outcome,
                idle_at_ms,
            },
            (Running(id), TurnEvent::Lost) => Unobserved(id.clone()),
            (Unknown | Idle, TurnEvent::Idle) => Idle,
            (_, event) => {
                return Err(TransitionError::NotAllowed {
                    state: state.state_tag(),
                    event: event.event_tag(),
                });
            }
        };
        Ok((next, vec![]))
    }
    fn transitions() -> &'static [Transition] {
        &[
            Transition {
                from: "unknown",
                event: "start",
                to: "running",
                terminal: false,
            },
            Transition {
                from: "idle",
                event: "start",
                to: "running",
                terminal: false,
            },
            Transition {
                from: "running",
                event: "start",
                to: "running",
                terminal: false,
            },
            Transition {
                from: "unobserved",
                event: "start",
                to: "running",
                terminal: false,
            },
            Transition {
                from: "ended",
                event: "start",
                to: "running",
                terminal: false,
            },
            Transition {
                from: "running",
                event: "finish",
                to: "ended",
                terminal: false,
            },
            Transition {
                from: "unobserved",
                event: "finish",
                to: "ended",
                terminal: false,
            },
            Transition {
                from: "running",
                event: "lost",
                to: "unobserved",
                terminal: false,
            },
            Transition {
                from: "unknown",
                event: "idle",
                to: "idle",
                terminal: false,
            },
            Transition {
                from: "idle",
                event: "idle",
                to: "idle",
                terminal: false,
            },
        ]
    }
}
impl StateTag for Availability {
    fn state_tag(&self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Open => "open",
            Self::Closing(_) => "closing",
            Self::Closed => "closed",
            Self::Reopening(_) => "reopening",
            Self::Archived => "archived",
        }
    }
    fn is_terminal(&self) -> bool {
        self == &Self::Archived
    }
}
#[derive(Clone)]
pub enum AvailabilityEvent {
    Opened,
    Close(String),
    Closed,
    Reopen(String),
    Archived,
}
impl EventTag for AvailabilityEvent {
    fn event_tag(&self) -> &'static str {
        match self {
            Self::Opened => "opened",
            Self::Close(_) => "close",
            Self::Closed => "closed",
            Self::Reopen(_) => "reopen",
            Self::Archived => "archived",
        }
    }
}
struct AvailabilityMachine;
impl StateMachine for AvailabilityMachine {
    type State = Availability;
    type Event = AvailabilityEvent;
    type Error = Refused;
    type Effect = ();
    fn transition(state: &Availability, event: AvailabilityEvent) -> StateMachineResult<Self> {
        use Availability::{Archived, Closed, Closing, Open, Reopening, Unknown};
        let next = match (state, event) {
            (Archived, event) => {
                return Err(TransitionError::NotAllowed {
                    state: state.state_tag(),
                    event: event.event_tag(),
                });
            }
            (_, AvailabilityEvent::Opened) => Open,
            (_, AvailabilityEvent::Closed) => Closed,
            (_, AvailabilityEvent::Archived) => Archived,
            (Open | Unknown | Closing(_), AvailabilityEvent::Close(id)) => Closing(id),
            (Closed | Reopening(_), AvailabilityEvent::Reopen(id)) => Reopening(id),
            (_, event) => {
                return Err(TransitionError::NotAllowed {
                    state: state.state_tag(),
                    event: event.event_tag(),
                });
            }
        };
        Ok((next, vec![]))
    }
    fn transitions() -> &'static [Transition] {
        &[
            Transition {
                from: "unknown",
                event: "opened",
                to: "open",
                terminal: false,
            },
            Transition {
                from: "open",
                event: "opened",
                to: "open",
                terminal: false,
            },
            Transition {
                from: "closing",
                event: "opened",
                to: "open",
                terminal: false,
            },
            Transition {
                from: "closed",
                event: "opened",
                to: "open",
                terminal: false,
            },
            Transition {
                from: "reopening",
                event: "opened",
                to: "open",
                terminal: false,
            },
            Transition {
                from: "unknown",
                event: "closed",
                to: "closed",
                terminal: false,
            },
            Transition {
                from: "open",
                event: "closed",
                to: "closed",
                terminal: false,
            },
            Transition {
                from: "closing",
                event: "closed",
                to: "closed",
                terminal: false,
            },
            Transition {
                from: "closed",
                event: "closed",
                to: "closed",
                terminal: false,
            },
            Transition {
                from: "reopening",
                event: "closed",
                to: "closed",
                terminal: false,
            },
            Transition {
                from: "unknown",
                event: "archived",
                to: "archived",
                terminal: true,
            },
            Transition {
                from: "open",
                event: "archived",
                to: "archived",
                terminal: true,
            },
            Transition {
                from: "closing",
                event: "archived",
                to: "archived",
                terminal: true,
            },
            Transition {
                from: "closed",
                event: "archived",
                to: "archived",
                terminal: true,
            },
            Transition {
                from: "reopening",
                event: "archived",
                to: "archived",
                terminal: true,
            },
            Transition {
                from: "unknown",
                event: "close",
                to: "closing",
                terminal: false,
            },
            Transition {
                from: "open",
                event: "close",
                to: "closing",
                terminal: false,
            },
            Transition {
                from: "closing",
                event: "close",
                to: "closing",
                terminal: false,
            },
            Transition {
                from: "closed",
                event: "reopen",
                to: "reopening",
                terminal: false,
            },
            Transition {
                from: "reopening",
                event: "reopen",
                to: "reopening",
                terminal: false,
            },
        ]
    }
}
#[cfg(test)]
#[path = "chat_state_test.rs"]
mod tests;
