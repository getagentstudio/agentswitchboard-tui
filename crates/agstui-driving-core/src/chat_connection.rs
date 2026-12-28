//! The foreground chat owns one connection. A closed relay cannot redial.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LossCause {
    Link,
    Router,
    Central,
    Relay,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ChatConnection {
    #[default]
    Live,
    Lost {
        since: u64,
        cause: LossCause,
    },
    Returning {
        since: u64,
    },
}
impl ChatConnection {
    pub fn live(self) -> bool {
        self == Self::Live
    }
    pub fn relay_closed(self) -> bool {
        matches!(
            self,
            Self::Lost {
                cause: LossCause::Relay,
                ..
            }
        )
    }
    pub fn since(self) -> Option<u64> {
        match self {
            Self::Live => None,
            Self::Lost { since, .. } | Self::Returning { since } => Some(since),
        }
    }
    fn change(&mut self, event: ConnectionEvent) {
        if let Ok((next, _)) = ConnectionMachine::transition(self, event) {
            *self = next;
        }
    }
    pub fn lose(&mut self, at: u64, cause: LossCause) {
        self.change(ConnectionEvent::Lost(at, cause));
    }
    pub fn returning(&mut self, at: u64) {
        self.change(ConnectionEvent::Return(at));
    }
    pub fn restored(&mut self) {
        self.change(ConnectionEvent::Restored);
    }
    pub fn local_time(self, convert: impl FnOnce(u64) -> u64) -> Self {
        match self {
            Self::Live => Self::Live,
            Self::Lost { since, cause } => Self::Lost {
                since: convert(since),
                cause,
            },
            Self::Returning { since } => Self::Returning {
                since: convert(since),
            },
        }
    }
}

use state_machine_core::{
    EventTag, RefusalTag, StateMachine, StateMachineResult, StateTag, Transition, TransitionError,
};
impl StateTag for ChatConnection {
    fn state_tag(&self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Returning { .. } => "returning",
            Self::Lost {
                cause: LossCause::Relay,
                ..
            } => "closed",
            Self::Lost { .. } => "lost",
        }
    }
    fn is_terminal(&self) -> bool {
        self.relay_closed()
    }
}
#[derive(Clone, Copy)]
enum ConnectionEvent {
    Lost(u64, LossCause),
    Return(u64),
    Restored,
}
impl EventTag for ConnectionEvent {
    fn event_tag(&self) -> &'static str {
        match self {
            Self::Lost(_, LossCause::Relay) => "close",
            Self::Lost(..) => "loss",
            Self::Return(_) => "return",
            Self::Restored => "restored",
        }
    }
}
struct ConnectionMachine;
enum Refused {}
impl RefusalTag for Refused {
    fn refusal_tag(&self) -> &'static str {
        match *self {}
    }
}
impl StateMachine for ConnectionMachine {
    type State = ChatConnection;
    type Event = ConnectionEvent;
    type Error = Refused;
    type Effect = ();
    fn transition(state: &ChatConnection, event: ConnectionEvent) -> StateMachineResult<Self> {
        if state.relay_closed() {
            return Err(TransitionError::NotAllowed {
                state: state.state_tag(),
                event: event.event_tag(),
            });
        }
        let next = match event {
            ConnectionEvent::Lost(at, cause) => ChatConnection::Lost {
                since: state.since().unwrap_or(at),
                cause: match (*state, cause) {
                    (ChatConnection::Lost { cause, .. }, LossCause::Link) => cause,
                    _ => cause,
                },
            },
            ConnectionEvent::Return(at) => ChatConnection::Returning {
                since: state.since().unwrap_or(at),
            },
            ConnectionEvent::Restored => ChatConnection::Live,
        };
        Ok((next, vec![]))
    }
    fn transitions() -> &'static [Transition] {
        &[
            Transition {
                from: "live",
                event: "loss",
                to: "lost",
                terminal: false,
            },
            Transition {
                from: "returning",
                event: "loss",
                to: "lost",
                terminal: false,
            },
            Transition {
                from: "lost",
                event: "loss",
                to: "lost",
                terminal: false,
            },
            Transition {
                from: "live",
                event: "close",
                to: "closed",
                terminal: true,
            },
            Transition {
                from: "returning",
                event: "close",
                to: "closed",
                terminal: true,
            },
            Transition {
                from: "lost",
                event: "close",
                to: "closed",
                terminal: true,
            },
            Transition {
                from: "live",
                event: "return",
                to: "returning",
                terminal: false,
            },
            Transition {
                from: "returning",
                event: "return",
                to: "returning",
                terminal: false,
            },
            Transition {
                from: "lost",
                event: "return",
                to: "returning",
                terminal: false,
            },
            Transition {
                from: "live",
                event: "restored",
                to: "live",
                terminal: false,
            },
            Transition {
                from: "returning",
                event: "restored",
                to: "live",
                terminal: false,
            },
            Transition {
                from: "lost",
                event: "restored",
                to: "live",
                terminal: false,
            },
        ]
    }
}
#[cfg(test)]
#[path = "chat_connection_test.rs"]
mod tests;
