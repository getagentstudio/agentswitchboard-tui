//! Which directory change is safe, and when a lost link needs a dial or just another ticket.

use std::fmt;
use std::time::Duration;

use agentstudio_link_core::{DirectoryFeedEvent, PeerIdentityRecord};
use agentstudio_link_wire::ConnectionNumber;

pub const FIRST_REDIAL_BACKOFF: Duration = Duration::from_secs(1);
pub const MAX_REDIAL_BACKOFF: Duration = Duration::from_secs(30);

#[derive(Clone, PartialEq, Eq)]
pub enum PeerReloadAction {
    Unchanged,
    Delta(DirectoryFeedEvent),
    Snapshot(DirectoryFeedEvent),
}

// The feed event's derived Debug includes the whole public key.
impl fmt::Debug for PeerReloadAction {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Unchanged => "Unchanged",
            Self::Delta(_) => "Delta(<peer>)",
            Self::Snapshot(_) => "Snapshot(<peer>)",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PeerReloadRefusal {
    #[error("the peer identity target changed")]
    TargetChanged,
    #[error("the peer generation regressed")]
    GenerationRegressed { current: u64, received: u64 },
}

/// Pin the original target, but compare generations against the last successful reload.
/// A same-generation edit requires a whole snapshot.
pub fn evaluate_peer_reload(
    initial: &PeerIdentityRecord,
    current: &PeerIdentityRecord,
    next: &PeerIdentityRecord,
    current_cursor: u64,
) -> Result<PeerReloadAction, PeerReloadRefusal> {
    if next.machine_id != initial.machine_id || next.organization_id != initial.organization_id {
        return Err(PeerReloadRefusal::TargetChanged);
    }
    if next.generation < current.generation {
        return Err(PeerReloadRefusal::GenerationRegressed {
            current: current.generation,
            received: next.generation,
        });
    }
    if next == current {
        return Ok(PeerReloadAction::Unchanged);
    }
    let cursor = current_cursor.saturating_add(1);
    if next.generation > current.generation {
        Ok(PeerReloadAction::Delta(
            DirectoryFeedEvent::PeerIdentityChanged {
                cursor,
                record: next.clone(),
            },
        ))
    } else {
        Ok(PeerReloadAction::Snapshot(DirectoryFeedEvent::Snapshot {
            cursor,
            records: vec![next.clone()],
        }))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReconnectState {
    Connected {
        connection: ConnectionNumber,
    },
    Disconnected {
        last_lost: ConnectionNumber,
        backoff: Duration,
    },
    AwaitingTicket {
        connection: ConnectionNumber,
        last_lost: ConnectionNumber,
        backoff: Duration,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReconnectEvent {
    LinkLost(ConnectionNumber),
    LinkLostWhilePaused {
        connection: ConnectionNumber,
        delay: Duration,
    },
    LoginPausedUntil(Duration),
    DialSucceeded(ConnectionNumber),
    DialFailed,
    TicketAccepted(ConnectionNumber),
    TicketRefused(ConnectionNumber),
    TicketTimedOut(ConnectionNumber),
    WakeImmediate,
    BackoffElapsed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReconnectAction {
    Idle,
    DialNow,
    PresentTicketNow,
    WaitBackoff(Duration),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReconnectMachine {
    state: ReconnectState,
}

impl ReconnectMachine {
    pub fn connected(connection: ConnectionNumber) -> Self {
        Self {
            state: ReconnectState::Connected { connection },
        }
    }

    pub fn state(&self) -> ReconnectState {
        self.state
    }

    /// Idle leaves any outstanding wait intact unless the matching ticket was accepted.
    #[must_use]
    pub fn apply(&mut self, event: ReconnectEvent) -> ReconnectAction {
        use ReconnectAction::{DialNow, Idle, PresentTicketNow, WaitBackoff};
        use ReconnectEvent::{
            BackoffElapsed, DialFailed, DialSucceeded, LinkLost, LinkLostWhilePaused,
            LoginPausedUntil, TicketAccepted, TicketRefused, TicketTimedOut, WakeImmediate,
        };
        use ReconnectState::{AwaitingTicket, Connected, Disconnected};

        match &mut self.state {
            Connected { connection } => match event {
                LinkLost(lost) if lost == *connection => {
                    self.state = Disconnected {
                        last_lost: lost,
                        backoff: FIRST_REDIAL_BACKOFF,
                    };
                    DialNow
                }
                LinkLostWhilePaused {
                    connection: lost,
                    delay,
                } if lost == *connection => {
                    self.state = Disconnected {
                        last_lost: lost,
                        backoff: FIRST_REDIAL_BACKOFF,
                    };
                    WaitBackoff(delay)
                }
                _ => Idle,
            },
            Disconnected { last_lost, backoff } => match event {
                DialSucceeded(connection) if connection > *last_lost => {
                    self.state = AwaitingTicket {
                        connection,
                        last_lost: *last_lost,
                        backoff: *backoff,
                    };
                    Idle
                }
                DialFailed => WaitBackoff(advance_backoff(backoff)),
                LoginPausedUntil(delay) => WaitBackoff(delay),
                BackoffElapsed => DialNow,
                WakeImmediate => {
                    *backoff = FIRST_REDIAL_BACKOFF;
                    DialNow
                }
                _ => Idle,
            },
            AwaitingTicket {
                connection,
                backoff,
                ..
            } => match event {
                LinkLost(lost) if lost == *connection => {
                    let delay = advance_backoff(backoff);
                    self.state = Disconnected {
                        last_lost: lost,
                        backoff: *backoff,
                    };
                    WaitBackoff(delay)
                }
                LinkLostWhilePaused {
                    connection: lost,
                    delay,
                } if lost == *connection => {
                    self.state = Disconnected {
                        last_lost: lost,
                        backoff: *backoff,
                    };
                    WaitBackoff(delay)
                }
                TicketAccepted(answer) if answer == *connection => {
                    self.state = Connected { connection: answer };
                    Idle
                }
                TicketRefused(answer) | TicketTimedOut(answer) if answer == *connection => {
                    WaitBackoff(advance_backoff(backoff))
                }
                LoginPausedUntil(delay) => WaitBackoff(delay),
                BackoffElapsed => PresentTicketNow,
                WakeImmediate => {
                    *backoff = FIRST_REDIAL_BACKOFF;
                    PresentTicketNow
                }
                _ => Idle,
            },
        }
    }
}

fn advance_backoff(backoff: &mut Duration) -> Duration {
    let delay = *backoff;
    *backoff = delay.saturating_mul(2).min(MAX_REDIAL_BACKOFF);
    delay
}

#[cfg(test)]
#[path = "gateway_reconnect_plan_test.rs"]
mod tests;
