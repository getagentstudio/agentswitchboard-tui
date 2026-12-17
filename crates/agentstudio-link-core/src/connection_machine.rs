//! The connection machine (M5): one connection at a time. It owns the link's
//! current connection and its number, lets only that connection's data
//! through, and dials the next one only after the old one is closed (R15,
//! R17, R33).

use agentstudio_link_wire::ConnectionNumber;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionState {
    /// Nothing is dialled.
    Down,
    /// One connection is being dialled.
    Connecting { number: ConnectionNumber },
    /// The current connection; only data naming this number is let through.
    Connected { number: ConnectionNumber },
    /// The old connection while it closes; nothing from it is let through.
    Lost { number: ConnectionNumber },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionEvent {
    /// A destination is known: dial the next number.
    DestinationKnown,
    /// The far end proved itself for this dial.
    Authenticated { number: ConnectionNumber },
    /// The dial was refused or timed out.
    DialFailed { number: ConnectionNumber },
    /// The connection closed, went idle or got stuck.
    Lost { number: ConnectionNumber },
    /// The old connection is fully closed.
    OldClosed { number: ConnectionNumber },
}

/// Whether data naming a connection is let through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataAdmission {
    Current,
    /// Dropped and counted: it names an old or unknown connection.
    Dropped,
}

/// An event that does not apply in the current state; the state is
/// unchanged and the refusal is counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RefusedConnectionEvent;

#[derive(Clone, Debug)]
pub struct ConnectionMachine {
    state: ConnectionState,
    last_dialled: u64,
    refused_events: u64,
    dropped_data: u64,
}

impl Default for ConnectionMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl ConnectionMachine {
    pub fn new() -> Self {
        Self {
            state: ConnectionState::Down,
            last_dialled: 0,
            refused_events: 0,
            dropped_data: 0,
        }
    }

    pub fn state(&self) -> ConnectionState {
        self.state
    }

    /// The connection whose data is let through, if one is up.
    pub fn current(&self) -> Option<ConnectionNumber> {
        match self.state {
            ConnectionState::Connected { number } => Some(number),
            _ => None,
        }
    }

    pub fn refused_events(&self) -> u64 {
        self.refused_events
    }

    pub fn dropped_data(&self) -> u64 {
        self.dropped_data
    }

    pub fn apply(&mut self, event: ConnectionEvent) -> Result<(), RefusedConnectionEvent> {
        let next = match (self.state, event) {
            (ConnectionState::Down, ConnectionEvent::DestinationKnown) => {
                self.last_dialled += 1;
                ConnectionState::Connecting {
                    number: ConnectionNumber(self.last_dialled),
                }
            }
            (
                ConnectionState::Connecting { number },
                ConnectionEvent::Authenticated {
                    number: event_number,
                },
            ) if number == event_number => ConnectionState::Connected { number },
            (
                ConnectionState::Connecting { number },
                ConnectionEvent::DialFailed {
                    number: event_number,
                },
            ) if number == event_number => ConnectionState::Down,
            (
                ConnectionState::Connected { number },
                ConnectionEvent::Lost {
                    number: event_number,
                },
            ) if number == event_number => ConnectionState::Lost { number },
            (
                ConnectionState::Lost { number },
                ConnectionEvent::OldClosed {
                    number: event_number,
                },
            ) if number == event_number => ConnectionState::Down,
            _ => {
                self.refused_events += 1;
                return Err(RefusedConnectionEvent);
            }
        };
        self.state = next;
        Ok(())
    }

    /// Lets data through only when it names the current connection.
    pub fn admit_data(&mut self, number: ConnectionNumber) -> DataAdmission {
        if self.current() == Some(number) {
            DataAdmission::Current
        } else {
            self.dropped_data += 1;
            DataAdmission::Dropped
        }
    }
}

#[cfg(test)]
#[path = "connection_machine_test.rs"]
mod connection_machine_test;
