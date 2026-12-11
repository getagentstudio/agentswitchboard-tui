//! V16's scripted Router: it stays consistent with itself (it saves a
//! request at most once, never saves one it retired or cancelled, and
//! answers status from what it holds), and each receipt it gives names a
//! state from session-stream R62's full list. The oracle in
//! `v16_command_oracle.rs` checks the machines against what it said.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use agentstudio_link_core::{CallAnswer, CallStep, CommandId, RouterCommandState};
use agentstudio_link_wire::{CommandRefusalReason, EventNumber};
use hegel::TestCase;
use hegel::generators as gs;

use crate::v16_command_oracle::SeenCall;

/// The scripted Router: what it saved, retired and cancelled.
#[derive(Debug, Default)]
pub struct RouterWorld {
    admissions: BTreeMap<CommandId, (u32, EventNumber)>,
    retired: BTreeSet<CommandId>,
    cancelled: BTreeSet<CommandId>,
    next_receipt: u64,
}

impl RouterWorld {
    /// A request reached the Router: saved once, unless retired or
    /// cancelled. Every arrival is counted, so a resend shows as a second.
    pub fn arrive(&mut self, command_id: CommandId) -> Option<EventNumber> {
        if self.retired.contains(&command_id) || self.cancelled.contains(&command_id) {
            return None;
        }
        self.next_receipt += 1;
        let receipt = EventNumber(self.next_receipt);
        let entry = self.admissions.entry(command_id).or_insert((0, receipt));
        entry.0 += 1;
        Some(entry.1)
    }

    pub fn receipt(&self, command_id: CommandId) -> Option<EventNumber> {
        self.admissions
            .get(&command_id)
            .map(|(_, receipt)| *receipt)
    }

    pub fn retire(&mut self, command_id: CommandId) {
        self.retired.insert(command_id);
    }

    pub fn cancel(&mut self, command_id: CommandId) {
        self.cancelled.insert(command_id);
    }

    pub fn was_cancelled(&self, command_id: CommandId) -> bool {
        self.cancelled.contains(&command_id)
    }

    /// The most times any one request was saved: never more than one.
    pub fn most_admissions(&self) -> u32 {
        self.admissions
            .values()
            .map(|(count, _)| *count)
            .max()
            .unwrap_or(0)
    }

    /// The Router's answer to one call: the success, or any answer it could
    /// truthfully give from what it holds.
    pub fn answer(&mut self, tc: &TestCase, seen: &SeenCall, success: bool) -> CallAnswer {
        let command_id = seen.command_id;
        let choice = if success {
            0
        } else {
            tc.draw(gs::integers::<u8>().max_value(3))
        };
        let refused = || CallAnswer::Refused(tc.draw(gs::sampled_from(REFUSALS.to_vec())));
        match &seen.step {
            CallStep::Submit
            | CallStep::Interrupt
            | CallStep::BodyRange
            | CallStep::StageFinalize { .. } => match choice {
                0 => self.arrive(command_id).map_or(
                    CallAnswer::Refused(CommandRefusalReason::BadRequest),
                    |receipt| CallAnswer::OnRecord {
                        receipt,
                        state: drawn_router_state(tc),
                    },
                ),
                1 => refused(),
                _ => {
                    if tc.draw(gs::booleans()) {
                        self.arrive(command_id);
                    }
                    CallAnswer::Unavailable
                }
            },
            CallStep::Status => match (self.receipt(command_id), choice) {
                (Some(receipt), 0 | 1) => CallAnswer::OnRecord {
                    receipt,
                    state: drawn_router_state(tc),
                },
                (None, 0 | 1) => {
                    self.retire(command_id);
                    CallAnswer::NotAdmitted
                }
                (_, 2) => CallAnswer::CannotTellYet,
                _ => CallAnswer::Unavailable,
            },
            CallStep::StageBegin { .. } => match choice {
                0 | 1 => CallAnswer::Staging {
                    stage_id: format!("stage-{}", command_id.0.as_u128()),
                    expires_in: Duration::from_secs(
                        tc.draw(gs::integers::<u64>().min_value(1).max_value(400)),
                    ),
                },
                2 => refused(),
                _ => CallAnswer::Unavailable,
            },
            CallStep::StagePiece { .. } => match choice {
                0 | 1 => CallAnswer::PieceTaken,
                2 => refused(),
                _ => CallAnswer::Unavailable,
            },
            CallStep::StageCancel { .. } => match choice {
                0 | 1 => {
                    self.cancel(command_id);
                    CallAnswer::StageCancelled
                }
                2 => refused(),
                _ => CallAnswer::Unavailable,
            },
        }
    }
}

const REFUSALS: [CommandRefusalReason; 3] = [
    CommandRefusalReason::NotAdmitted,
    CommandRefusalReason::BadRequest,
    CommandRefusalReason::NoRoom,
];

/// Any state a receipt may hold a request in, from session-stream R62's
/// full list, a recorded refusal with a drawn reason included.
fn drawn_router_state(tc: &TestCase) -> RouterCommandState {
    match tc.draw(gs::integers::<u8>().max_value(12)) {
        0 => RouterCommandState::Received,
        1 => RouterCommandState::Queued,
        2 => RouterCommandState::Paused,
        3 => RouterCommandState::Claimed,
        4 => RouterCommandState::Placed,
        5 => RouterCommandState::SeenAtAgent,
        6 => RouterCommandState::Ended,
        7 => RouterCommandState::FailedBeforeEffect,
        8 => RouterCommandState::MayHaveHappened,
        9 => RouterCommandState::Cancelled,
        10 => RouterCommandState::PulledBack,
        11 => RouterCommandState::Expired,
        _ => RouterCommandState::Refused {
            reason: tc.draw(gs::text().max_size(64)),
        },
    }
}
