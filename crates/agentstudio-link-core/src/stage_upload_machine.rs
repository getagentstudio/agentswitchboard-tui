//! The stage machine for a prompt sent in pieces (R50, D18): a prompt over
//! the inline bound is sent as begin, pieces of at most 16 KiB numbered from
//! 0 with no gap, and finalize. Room for the stage is reserved before begin
//! and refused when it does not fit (A34), a session holds at most A18's
//! count of open stages, a stage stops at its expiry (A36), and a stop
//! cancels it before it is admitted (R49). Its reservation is released the
//! moment the stage stops sending: cancelled, expired, abandoned or ended.
//!
//! Pure: the clock is passed in, and the per-call bound (A17) belongs to
//! the command machine that owns this one.

use std::collections::BTreeMap;
use std::time::Duration;

use agentstudio_link_wire::wire_limits::{
    COMMAND_INLINE_MAX_BYTES, COMMAND_QUEUE_MAX_ENTRIES, STAGE_EXPIRY_LIMIT,
};
use agentstudio_link_wire::wire_messages::MAX_SESSION_ID_BYTES;
use agentstudio_link_wire::{MAX_STAGE_ID_BYTES, SessionRef};

use crate::command_call_types::{CallStep, CommandId};
use crate::link_instant::LinkInstant;
use crate::stage_piece_plan::StagePiecePlan;

/// Where one stage is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StagePhase {
    /// Begin is queued or on the link; the Router has named no stage yet.
    /// A stop arriving now is kept and acted on when begin is answered.
    AwaitingBegin { cancel_requested: bool },
    /// Pieces are going up: `next_seq` and `sent_bytes` count the pieces
    /// handed out so far.
    Open {
        stage_id: String,
        expires_at: LinkInstant,
        next_seq: u32,
        sent_bytes: usize,
    },
    /// Every piece was taken and finalize is queued, not yet sent: still
    /// staging, so a stop cancels it and its expiry still holds (A36, R49).
    Finalizing {
        stage_id: String,
        expires_at: LinkInstant,
    },
    /// Finalize is on the link: whether the prompt is admitted is the
    /// Router's to say; the call bound (A17) applies, not the expiry.
    FinalizeSent { stage_id: String },
    /// A stop cancelled it; cancel is queued or on the link.
    Cancelling { stage_id: String },
}

/// Why a stage is not opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum StageRefusal {
    #[error("a prompt within the inline bound goes inline, not in pieces")]
    InlineSized,
    #[error("the session already holds the most open stages")]
    TooManyStages,
    #[error("the stage does not fit the room reserved for stages")]
    NoRoom,
}

/// What a stop did to one stage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StageCancelOutcome {
    /// No stage for this command.
    NotStaged,
    /// Begin is not answered: the reservation is released and cancel waits
    /// for the stage's id.
    AwaitingBegin,
    /// The cancel to send.
    Cancel(CallStep),
    /// Finalize has left, or already cancelling: the ordinary command rules
    /// apply.
    Untouched,
}

#[derive(Clone, Debug)]
struct StageRecord {
    session: SessionRef,
    /// Where the body is cut into pieces; it names the body's length.
    plan: StagePiecePlan,
    reserved_bytes: usize,
    phase: StagePhase,
}

/// Tracked memory per stage: its map entry plus the longest session id and
/// stage id it may hold; a plan's cut list is counted beside it.
pub const STAGE_RECORD_BYTES: usize =
    std::mem::size_of::<(CommandId, StageRecord)>() + MAX_SESSION_ID_BYTES + MAX_STAGE_ID_BYTES;

#[derive(Clone, Debug)]
pub struct StageUploadMachine {
    stages: BTreeMap<CommandId, StageRecord>,
    reserved_bytes: usize,
    budget_bytes: usize,
}

impl StageUploadMachine {
    /// A machine that reserves at most `budget_bytes` across its stages:
    /// the worst case for assembling, which A34 measures; it is passed in.
    pub fn new(budget_bytes: usize) -> Self {
        Self {
            stages: BTreeMap::new(),
            reserved_bytes: 0,
            budget_bytes,
        }
    }

    pub fn reserved_bytes(&self) -> usize {
        self.reserved_bytes
    }

    pub fn budget_bytes(&self) -> usize {
        self.budget_bytes
    }

    pub fn len(&self) -> usize {
        self.stages.len()
    }

    /// The memory the stage records themselves hold (the reserved body room
    /// is counted apart, in `reserved_bytes`).
    pub fn tracked_bytes(&self) -> usize {
        self.stages.len() * STAGE_RECORD_BYTES
            + self
                .stages
                .values()
                .map(|record| record.plan.tracked_bytes())
                .sum::<usize>()
    }

    pub fn is_empty(&self) -> bool {
        self.stages.is_empty()
    }

    pub fn phase(&self, command_id: CommandId) -> Option<&StagePhase> {
        self.stages.get(&command_id).map(|record| &record.phase)
    }

    /// The commands with a stage on `session`, in command order.
    pub fn stages_of(&self, session: &SessionRef) -> Vec<CommandId> {
        self.stages
            .iter()
            .filter(|(_, record)| &record.session == session)
            .map(|(command_id, _)| *command_id)
            .collect()
    }

    /// Reserves room for a prompt of `body_bytes` cut every 16 KiB and
    /// returns its begin, or refuses before anything is reserved.
    pub fn reserve(
        &mut self,
        command_id: CommandId,
        session: SessionRef,
        body_bytes: usize,
    ) -> Result<CallStep, StageRefusal> {
        let plan = StagePiecePlan::Fixed { body_bytes };
        self.reserve_planned(command_id, session, plan, body_bytes)
    }

    /// Reserves room for a prompt cut as `plan` says (a text body on its
    /// character boundaries) and returns its begin, or refuses before
    /// anything is reserved. Its encoded request, `request_bytes`, alone
    /// decides that it goes in pieces (A19): a request within the inline
    /// bound is refused as `InlineSized`, however long its body.
    pub fn reserve_planned(
        &mut self,
        command_id: CommandId,
        session: SessionRef,
        plan: StagePiecePlan,
        request_bytes: usize,
    ) -> Result<CallStep, StageRefusal> {
        let body_bytes = plan.body_bytes();
        if request_bytes <= COMMAND_INLINE_MAX_BYTES {
            return Err(StageRefusal::InlineSized);
        }
        if self.stages_of(&session).len() >= COMMAND_QUEUE_MAX_ENTRIES {
            return Err(StageRefusal::TooManyStages);
        }
        if body_bytes > self.budget_bytes.saturating_sub(self.reserved_bytes) {
            return Err(StageRefusal::NoRoom);
        }
        self.reserved_bytes += body_bytes;
        self.stages.insert(
            command_id,
            StageRecord {
                session,
                plan,
                reserved_bytes: body_bytes,
                phase: StagePhase::AwaitingBegin {
                    cancel_requested: false,
                },
            },
        );
        Ok(CallStep::StageBegin { body_bytes })
    }

    /// Begin answered "staging": the stage opens at the expiry the Router
    /// set, never past the ceiling (A36), and its first piece is returned;
    /// or, if a stop came while begin was on the link, its cancel.
    pub fn begun(
        &mut self,
        command_id: CommandId,
        stage_id: String,
        expires_in: Duration,
        now: LinkInstant,
    ) -> Option<CallStep> {
        let record = self.stages.get_mut(&command_id)?;
        let StagePhase::AwaitingBegin { cancel_requested } = record.phase else {
            return None;
        };
        if cancel_requested {
            record.phase = StagePhase::Cancelling {
                stage_id: stage_id.clone(),
            };
            return Some(CallStep::StageCancel { stage_id });
        }
        record.phase = StagePhase::Open {
            stage_id,
            expires_at: now.after(expires_in.min(STAGE_EXPIRY_LIMIT)),
            next_seq: 0,
            sent_bytes: 0,
        };
        Self::next_step(record)
    }

    /// One piece was taken: the next piece, or finalize after the last.
    pub fn piece_taken(&mut self, command_id: CommandId) -> Option<CallStep> {
        let record = self.stages.get_mut(&command_id)?;
        Self::next_step(record)
    }

    /// The step after the pieces handed out so far, for an open stage.
    fn next_step(record: &mut StageRecord) -> Option<CallStep> {
        let StagePhase::Open {
            stage_id,
            expires_at,
            next_seq,
            sent_bytes,
        } = &mut record.phase
        else {
            return None;
        };
        let Some(len) = record.plan.piece_at(*sent_bytes) else {
            let stage_id = std::mem::take(stage_id);
            record.phase = StagePhase::Finalizing {
                stage_id: stage_id.clone(),
                expires_at: *expires_at,
            };
            return Some(CallStep::StageFinalize { stage_id });
        };
        let step = CallStep::StagePiece {
            stage_id: stage_id.clone(),
            stage_seq: *next_seq,
            offset: *sent_bytes,
            len,
        };
        *next_seq += 1;
        *sent_bytes += len;
        Some(step)
    }

    /// The finalize the stage handed out has left on the link: from now on
    /// a stop or the expiry leaves it to the ordinary command rules.
    pub fn finalize_sent(&mut self, command_id: CommandId) {
        if let Some(record) = self.stages.get_mut(&command_id)
            && let StagePhase::Finalizing { stage_id, .. } = &mut record.phase
        {
            let stage_id = std::mem::take(stage_id);
            record.phase = StagePhase::FinalizeSent { stage_id };
        }
    }

    /// A stop for this command's stage (R49): a stage still staging (open,
    /// or its finalize queued and not sent) is cancelled and its room
    /// released at once; one whose finalize has left is left to the
    /// ordinary command rules.
    pub fn cancel(&mut self, command_id: CommandId) -> StageCancelOutcome {
        let Some(record) = self.stages.get_mut(&command_id) else {
            return StageCancelOutcome::NotStaged;
        };
        let outcome = match &mut record.phase {
            StagePhase::AwaitingBegin { cancel_requested } => {
                *cancel_requested = true;
                StageCancelOutcome::AwaitingBegin
            }
            StagePhase::Open { stage_id, .. } | StagePhase::Finalizing { stage_id, .. } => {
                let stage_id = std::mem::take(stage_id);
                record.phase = StagePhase::Cancelling {
                    stage_id: stage_id.clone(),
                };
                StageCancelOutcome::Cancel(CallStep::StageCancel { stage_id })
            }
            StagePhase::FinalizeSent { .. } | StagePhase::Cancelling { .. } => {
                return StageCancelOutcome::Untouched;
            }
        };
        self.reserved_bytes -= record.reserved_bytes;
        record.reserved_bytes = 0;
        outcome
    }

    /// Stages still staging (open, or finalize queued and not sent) whose
    /// expiry has come: forgotten and released; their commands are returned
    /// so their fate can be asked.
    pub fn expire(&mut self, now: LinkInstant) -> Vec<CommandId> {
        let expired: Vec<CommandId> =
            self.stages
                .iter()
                .filter(|(_, record)| match record.phase {
                    StagePhase::Open { expires_at, .. }
                    | StagePhase::Finalizing { expires_at, .. } => now.has_reached(expires_at),
                    StagePhase::AwaitingBegin { .. }
                    | StagePhase::FinalizeSent { .. }
                    | StagePhase::Cancelling { .. } => false,
                })
                .map(|(command_id, _)| *command_id)
                .collect();
        for command_id in &expired {
            self.forget(*command_id);
        }
        expired
    }

    /// The stage stops for good (ended, abandoned or cancelled): its record
    /// and reservation go. Returns the bytes released.
    pub fn forget(&mut self, command_id: CommandId) -> usize {
        let Some(record) = self.stages.remove(&command_id) else {
            return 0;
        };
        self.reserved_bytes -= record.reserved_bytes;
        record.reserved_bytes
    }
}

#[cfg(test)]
#[path = "stage_upload_machine_test.rs"]
mod stage_upload_machine_test;
