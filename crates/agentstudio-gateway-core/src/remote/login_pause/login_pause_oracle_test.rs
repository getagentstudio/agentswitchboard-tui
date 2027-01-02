//! Pure in-memory reference model oracle for `LoginPauseCoordinator` and
//! `ReconnectMachine` (shares zero transition code with the SUT).

use std::time::Duration;

use agentstudio_link_core::LinkInstant;
use agentstudio_link_wire::ConnectionNumber;
use uuid::Uuid;

use super::LoginPauseStatus;
use crate::remote::gateway_reconnect_plan::ReconnectState;

pub(super) fn marker(tag: u8) -> Uuid {
    let mut bytes = [tag; 16];
    bytes[6] = 0x70;
    bytes[8] = 0x80;
    Uuid::from_bytes(bytes)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OracleLink {
    Connected(u64),
    Disconnected(u64, usize),
    AwaitingTicket(u64, u64, usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct OraclePause(pub u64, pub usize, pub u64, pub Option<Uuid>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OracleDispatch {
    Idle,
    Pending(u64),
    InFlight(u64, u64, bool),
    DispatchedRetry(u64),
}

pub(super) struct Oracle {
    pub link: OracleLink,
    pub pause: Option<OraclePause>,
    pub next_gen: u64,
    pub wake_epoch: u64,
    pub dispatch: OracleDispatch,
    pub probe_in_flight: Option<u64>,
    pub marker_on_disk: Option<Uuid>,
    pub now_ms: u64,
}

impl Oracle {
    pub(super) fn new(first_conn: u64, start_ms: u64) -> Self {
        Self {
            link: OracleLink::Connected(first_conn),
            pause: None,
            next_gen: 1,
            wake_epoch: 0,
            dispatch: OracleDispatch::Idle,
            probe_in_flight: None,
            marker_on_disk: None,
            now_ms: start_ms,
        }
    }

    pub(super) fn reconnect_delay(step: usize) -> Duration {
        Duration::from_secs([1, 2, 4, 8, 16, 30][step.min(5)])
    }

    pub(super) fn pause_delay(step: usize) -> Duration {
        Duration::from_secs([60, 120, 240, 300][step.min(3)])
    }

    pub(super) fn expected_status(&self) -> LoginPauseStatus {
        match self.pause {
            None => LoginPauseStatus::Active,
            Some(OraclePause(generation, step, due_ms, baseline_marker)) => {
                LoginPauseStatus::Paused {
                    generation,
                    backoff: Self::pause_delay(step),
                    next_probe_at: LinkInstant::from_millis(due_ms),
                    baseline_marker,
                }
            }
        }
    }

    pub(super) fn expected_reconnect_state(&self) -> ReconnectState {
        match self.link {
            OracleLink::Connected(c) => ReconnectState::Connected {
                connection: ConnectionNumber(c),
            },
            OracleLink::Disconnected(last_lost, fail_step) => ReconnectState::Disconnected {
                last_lost: ConnectionNumber(last_lost),
                backoff: Self::reconnect_delay(fail_step),
            },
            OracleLink::AwaitingTicket(conn, last_lost, fail_step) => {
                ReconnectState::AwaitingTicket {
                    connection: ConnectionNumber(conn),
                    last_lost: ConnectionNumber(last_lost),
                    backoff: Self::reconnect_delay(fail_step),
                }
            }
        }
    }

    pub(super) fn latest_conn(&self) -> u64 {
        match self.link {
            OracleLink::Connected(c)
            | OracleLink::Disconnected(c, _)
            | OracleLink::AwaitingTicket(c, _, _) => c,
        }
    }

    pub(super) fn apply_login_required(&mut self, baseline: Option<Uuid>) -> (bool, u64, usize) {
        let (entered, step) = match self.pause {
            None => (true, 0),
            Some(OraclePause(_, prev, _, _)) => (false, (prev + 1).min(3)),
        };
        let due_ms = self
            .now_ms
            .saturating_add(u64::try_from(Self::pause_delay(step).as_millis()).unwrap());
        let generation = self.next_gen;
        self.next_gen = self.next_gen.saturating_add(1);
        self.pause = Some(OraclePause(generation, step, due_ms, baseline));
        self.dispatch = OracleDispatch::Idle;
        self.probe_in_flight = None;
        (entered, due_ms, step)
    }

    pub(super) fn apply_login_required_from(
        &mut self,
        expected_gen: Option<u64>,
        baseline: Option<Uuid>,
    ) -> (bool, u64, Option<usize>) {
        match (expected_gen, self.pause) {
            (None, None) => {
                let (entered, due_ms, step) = self.apply_login_required(baseline);
                (entered, due_ms, Some(step))
            }
            (Some(want), Some(OraclePause(cur, _, _, _))) if cur == want => {
                let (entered, due_ms, step) = self.apply_login_required(baseline);
                (entered, due_ms, Some(step))
            }
            (_, Some(OraclePause(_, _, due_ms, _))) => (false, due_ms, None),
            (Some(_), None) => (false, self.now_ms, None),
        }
    }
}
