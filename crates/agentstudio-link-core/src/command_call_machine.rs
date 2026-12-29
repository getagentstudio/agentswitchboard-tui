//! The gateway's command machine (M4, gw/DEL-05): the one owner of every
//! command a person's action makes, pure, with the clock passed in.
//!
//! - One request, sent once (R42): an action is saved under its command id
//!   before any call leaves, each of its steps is sent at most once, and a
//!   dropped link never resends anything; the next connection asks what
//!   happened, which is a question, never a send.
//! - The status question answers exactly one of four (R43): on record, not
//!   admitted (final), cannot tell yet, or unreachable.
//! - Every call is bounded by A17 (R44): a call unanswered at its bound
//!   leaves the command unknown and gives a prompt's text back, while a
//!   late answer still settles it.
//! - An interrupt and a status question go first (R49): they are taken
//!   ahead of every queued prompt and piece, and an interrupt cancels the
//!   session's stages not yet admitted.
//! - A prompt over the inline bound goes in pieces through the stage
//!   machine it owns (R50, D18).
//!
//! Answers are taken in the child module `command_answer_handling`, and
//! status questions asked in `command_status_questions`.
//!
//! Memory is bounded: at most `MAX_LIVE_COMMANDS` commands not yet ended,
//! each with a few calls queued and in flight (a send or piece, its cancel,
//! and at most `MAX_STATUS_CALLS_PER_COMMAND` status questions), and the
//! last `MAX_SETTLED_HISTORY` ended ids, so a replay of one is refused.

use std::collections::{BTreeMap, VecDeque};

pub use agentstudio_link_wire::wire_limits::LONG_COMMAND_GATEWAY_BUDGET;
use agentstudio_link_wire::wire_limits::{COMMAND_CALL_LIMIT, COMMAND_INLINE_MAX_BYTES};
use agentstudio_link_wire::wire_messages::MAX_SESSION_ID_BYTES;
use agentstudio_link_wire::{CommandPriority, MAX_STAGE_ID_BYTES, RequestId, SessionRef};

use crate::command_call_types::{
    CallStep, CommandAction, CommandEffect, CommandId, CommandSettlement, CommandState,
    ContentFingerprint, OutboundCall, SubmitRefusal, UnknownCause,
};
use crate::link_instant::LinkInstant;
use crate::stage_piece_plan::StagePiecePlan;
use crate::stage_upload_machine::{StageCancelOutcome, StageRefusal, StageUploadMachine};
use crate::upward_call_queue::{QueuedCall, UpwardCallQueue};

/// Commands not yet ended that the machine holds at once.
pub const MAX_LIVE_COMMANDS: usize = 64;
/// Ended command ids kept so a replay of one is refused.
pub const MAX_SETTLED_HISTORY: usize = 256;
/// Status questions a command may have on the link at once. Every question
/// sent is kept until it is answered, the command ends or the link drops,
/// so a late definitive answer to any of them settles it (R43); a further
/// question past this is refused, and none already sent is ever dropped.
pub const MAX_STATUS_CALLS_PER_COMMAND: usize = 4;

/// What the machine holds a command for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HeldAction {
    /// A person's action the machine took, with its request's digest.
    Taken {
        action: CommandAction,
        fingerprint: ContentFingerprint,
    },
    /// A command the machine never took (its gateway restarted, or forgot it), held only to ask
    /// its fate: nothing but the status question is ever sent for it (R42, R43).
    StatusOnly,
}

#[derive(Clone, Debug)]
struct CommandRecord {
    session: SessionRef,
    action: HeldAction,
    state: CommandState,
    /// When the screen's call must be answered (A17): the bound of the call
    /// last sent for this command.
    answer_by: Option<LinkInstant>,
    text_returned: bool,
}

#[derive(Clone, Debug)]
struct InFlightCall {
    command_id: CommandId,
    step: CallStep,
    deadline: LinkInstant,
    timed_out: bool,
}

/// Tracked memory per live command, per call in flight and per ended id.
pub const COMMAND_RECORD_BYTES: usize =
    std::mem::size_of::<(CommandId, CommandRecord)>() + MAX_SESSION_ID_BYTES;
pub const CALL_RECORD_BYTES: usize =
    std::mem::size_of::<(RequestId, InFlightCall)>() + MAX_STAGE_ID_BYTES;
pub const SETTLED_ID_BYTES: usize = std::mem::size_of::<CommandId>();

#[derive(Clone, Debug)]
pub struct CommandCallMachine {
    connected: bool,
    commands: BTreeMap<CommandId, CommandRecord>,
    settled: VecDeque<CommandId>,
    queue: UpwardCallQueue,
    calls: BTreeMap<RequestId, InFlightCall>,
    next_call: u64,
    stages: StageUploadMachine,
}

impl CommandCallMachine {
    /// Reserve from the same sequence for a call without a lasting command receipt.
    pub fn reserve_call_id(&mut self) -> RequestId {
        let id = RequestId(self.next_call);
        self.next_call += 1;
        id
    }
    /// A machine whose stages reserve at most `stage_budget_bytes` (A34).
    /// It starts with no connection.
    pub fn new(stage_budget_bytes: usize) -> Self {
        Self {
            connected: false,
            commands: BTreeMap::new(),
            settled: VecDeque::new(),
            queue: UpwardCallQueue::new(),
            calls: BTreeMap::new(),
            next_call: 0,
            stages: StageUploadMachine::new(stage_budget_bytes),
        }
    }

    pub fn is_connected(&self) -> bool {
        self.connected
    }

    /// A live command's state; `None` once it ended or if never taken.
    pub fn state(&self, command_id: CommandId) -> Option<CommandState> {
        self.commands.get(&command_id).map(|record| record.state)
    }

    /// True while this ended command's id is still remembered.
    pub fn has_settled(&self, command_id: CommandId) -> bool {
        self.settled.contains(&command_id)
    }

    pub fn stages(&self) -> &StageUploadMachine {
        &self.stages
    }

    pub fn live_commands(&self) -> usize {
        self.commands.len()
    }

    pub fn queued_calls(&self) -> usize {
        self.queue.len()
    }

    pub fn calls_in_flight(&self) -> usize {
        self.calls.len()
    }

    /// The rank of the call `next_call` would take now, if any (R49): a
    /// caller holding back its last upward slot for rank 1 reads it first.
    pub fn next_call_priority(&self) -> Option<CommandPriority> {
        if self.connected {
            self.queue.next_priority()
        } else {
            None
        }
    }

    /// The memory the machine holds, stage records included; the stages'
    /// reserved body room is `stages().reserved_bytes()`.
    pub fn tracked_bytes(&self) -> usize {
        self.commands.len() * COMMAND_RECORD_BYTES
            + self.calls.len() * CALL_RECORD_BYTES
            + self.settled.len() * SETTLED_ID_BYTES
            + self.queue.tracked_bytes()
            + self.stages.tracked_bytes()
    }

    /// A person's action: saved under its id, then queued in its rank. The
    /// same id with the same content is harmless and sends nothing more.
    pub fn submit(
        &mut self,
        command_id: CommandId,
        session: SessionRef,
        action: CommandAction,
        fingerprint: ContentFingerprint,
    ) -> Result<Vec<CommandEffect>, SubmitRefusal> {
        let plan = match action {
            CommandAction::Prompt { body_bytes } => Some(StagePiecePlan::Fixed { body_bytes }),
            CommandAction::Interrupt
            | CommandAction::BodyRange
            | CommandAction::LongSessionAction => None,
        };
        let request_bytes = match action {
            CommandAction::Prompt { body_bytes } => body_bytes,
            CommandAction::Interrupt
            | CommandAction::BodyRange
            | CommandAction::LongSessionAction => 0,
        };
        self.take(
            command_id,
            session,
            action,
            fingerprint,
            plan,
            request_bytes,
        )
    }

    /// A prompt sent in pieces cut as `plan` says (a text body on its
    /// character boundaries, as the Router's append takes it). Whether a
    /// prompt goes in pieces is decided by its encoded request,
    /// `request_bytes` (A19), never by its text: a short text whose request
    /// escapes past the inline bound is staged. Refused as `InlineSized`
    /// when the request fits one call.
    pub fn submit_staged(
        &mut self,
        command_id: CommandId,
        session: SessionRef,
        plan: StagePiecePlan,
        request_bytes: usize,
        fingerprint: ContentFingerprint,
    ) -> Result<Vec<CommandEffect>, SubmitRefusal> {
        let action = CommandAction::Prompt {
            body_bytes: plan.body_bytes(),
        };
        if request_bytes <= COMMAND_INLINE_MAX_BYTES {
            return Err(SubmitRefusal::InlineSized);
        }
        let plan = Some(plan);
        self.take(
            command_id,
            session,
            action,
            fingerprint,
            plan,
            request_bytes,
        )
    }

    fn take(
        &mut self,
        command_id: CommandId,
        session: SessionRef,
        action: CommandAction,
        fingerprint: ContentFingerprint,
        plan: Option<StagePiecePlan>,
        request_bytes: usize,
    ) -> Result<Vec<CommandEffect>, SubmitRefusal> {
        let held = HeldAction::Taken {
            action,
            fingerprint,
        };
        if let Some(record) = self.commands.get(&command_id) {
            let same = record.session == session && record.action == held;
            return if same {
                Ok(Vec::new())
            } else {
                Err(SubmitRefusal::ConflictingContent)
            };
        }
        if self.has_settled(command_id) {
            return Err(SubmitRefusal::AlreadySettled);
        }
        if self.commands.len() >= MAX_LIVE_COMMANDS {
            return Err(SubmitRefusal::TooManyCommands);
        }
        let step = match (action, plan) {
            (CommandAction::Prompt { body_bytes: 0 }, _) => return Err(SubmitRefusal::EmptyPrompt),
            (CommandAction::Prompt { body_bytes }, plan) => {
                let plan = plan.unwrap_or(StagePiecePlan::Fixed { body_bytes });
                match self
                    .stages
                    .reserve_planned(command_id, session.clone(), plan, request_bytes)
                {
                    Ok(begin) => begin,
                    Err(StageRefusal::InlineSized) => CallStep::Submit,
                    Err(StageRefusal::TooManyStages) => return Err(SubmitRefusal::TooManyStages),
                    Err(StageRefusal::NoRoom) => return Err(SubmitRefusal::NoRoom),
                }
            }
            (CommandAction::Interrupt, _) => CallStep::Interrupt,
            (CommandAction::LongSessionAction, _) => CallStep::Submit,
            (CommandAction::BodyRange, _) => CallStep::BodyRange,
        };
        self.commands.insert(
            command_id,
            CommandRecord {
                session: session.clone(),
                action: held,
                state: CommandState::PendingSend,
                answer_by: None,
                text_returned: false,
            },
        );
        self.queue.push(QueuedCall {
            command_id,
            session: session.clone(),
            step,
        });
        let mut effects = Vec::new();
        if action == CommandAction::Interrupt {
            effects.push(CommandEffect::CancelOpenStages {
                session: session.clone(),
            });
            effects.extend(self.cancel_stages(&session));
        }
        Ok(effects)
    }

    /// A stop cancels each of the session's stages not yet admitted (R49).
    fn cancel_stages(&mut self, session: &SessionRef) -> Vec<CommandEffect> {
        let mut effects = Vec::new();
        for command_id in self.stages.stages_of(session) {
            match self.stages.cancel(command_id) {
                StageCancelOutcome::AwaitingBegin => {
                    let begin_unsent = self.queue.holds(command_id, |step| {
                        matches!(step, CallStep::StageBegin { .. })
                    });
                    if begin_unsent {
                        effects.extend(self.settle(command_id, CommandSettlement::Cancelled));
                    }
                }
                StageCancelOutcome::Cancel(step) => {
                    self.queue.remove(command_id, CallStep::is_stage_step);
                    self.queue.push(QueuedCall {
                        command_id,
                        session: session.clone(),
                        step,
                    });
                }
                StageCancelOutcome::NotStaged | StageCancelOutcome::Untouched => {}
            }
        }
        effects
    }

    /// The link dropped: every call on it is gone, and every command with a
    /// call on it, or a stage under way, is unknown. Nothing is resent.
    pub fn connection_lost(&mut self) {
        self.connected = false;
        let cut: Vec<CommandId> = std::mem::take(&mut self.calls)
            .into_values()
            .map(|call| call.command_id)
            .collect();
        let under_way: Vec<CommandId> = self
            .commands
            .iter()
            .filter(|(command_id, record)| {
                matches!(
                    record.state,
                    CommandState::InFlight { .. }
                        | CommandState::Staging
                        | CommandState::CheckingStatus { .. }
                ) || (cut.contains(command_id)
                    && matches!(record.state, CommandState::Unknown { .. }))
            })
            .map(|(command_id, _)| *command_id)
            .collect();
        for command_id in under_way {
            self.abandon(command_id, UnknownCause::LinkDropped);
        }
    }

    /// Stops a command's stage and leaves the command unknown.
    fn abandon(&mut self, command_id: CommandId, cause: UnknownCause) {
        self.queue.remove(command_id, CallStep::is_stage_step);
        self.stages.forget(command_id);
        if let Some(record) = self.commands.get_mut(&command_id) {
            record.state = CommandState::Unknown { cause };
        }
    }

    /// Takes the next call to write, most urgent first (R49), and starts
    /// its bound (A17). Nothing is taken while the link is down.
    pub fn next_call(&mut self, now: LinkInstant) -> Option<OutboundCall> {
        if !self.connected {
            return None;
        }
        let queued = self.queue.pop_next()?;
        let call = self.reserve_call_id();
        let long_submit = queued.step == CallStep::Submit
            && self.commands.get(&queued.command_id).is_some_and(|record| {
                matches!(
                    record.action,
                    HeldAction::Taken {
                        action: CommandAction::LongSessionAction,
                        ..
                    }
                )
            });
        let deadline = now.after(if long_submit {
            LONG_COMMAND_GATEWAY_BUDGET
        } else {
            COMMAND_CALL_LIMIT
        });
        if let Some(record) = self.commands.get_mut(&queued.command_id) {
            match queued.step {
                CallStep::Status => {
                    record.state = CommandState::CheckingStatus {
                        call,
                        call_deadline: deadline,
                    };
                }
                CallStep::Submit | CallStep::Interrupt | CallStep::BodyRange => {
                    record.state = CommandState::InFlight {
                        call,
                        call_deadline: deadline,
                    };
                    record.answer_by = Some(deadline);
                }
                CallStep::StageBegin { .. }
                | CallStep::StagePiece { .. }
                | CallStep::StageFinalize { .. }
                | CallStep::StageCancel { .. } => {
                    record.state = CommandState::Staging;
                    record.answer_by = Some(deadline);
                }
            }
        }
        if matches!(queued.step, CallStep::StageFinalize { .. }) {
            // From here a stop or the stage's expiry leaves it to the Router.
            self.stages.finalize_sent(queued.command_id);
        }
        self.calls.insert(
            call,
            InFlightCall {
                command_id: queued.command_id,
                step: queued.step.clone(),
                deadline,
                timed_out: false,
            },
        );
        Some(OutboundCall {
            call,
            command_id: queued.command_id,
            session: queued.session,
            step: queued.step,
        })
    }

    /// The clock moved: calls past their bound, stages past their expiry,
    /// and prompts whose answer is due with their fate still unknown.
    pub fn tick(&mut self, now: LinkInstant) -> Vec<CommandEffect> {
        let mut passed = Vec::new();
        for (call, in_flight) in &mut self.calls {
            if !in_flight.timed_out && now.has_reached(in_flight.deadline) {
                in_flight.timed_out = true;
                passed.push((*call, in_flight.command_id, in_flight.step.is_stage_step()));
            }
        }
        for (call, command_id, stage_step) in passed {
            let Some(state) = self.state(command_id) else {
                continue;
            };
            match state {
                CommandState::CheckingStatus { call: asked, .. } if asked == call => {
                    // Kept on the link: a late definitive answer still
                    // settles the command (R43, R44).
                    self.set_state(command_id, CommandState::Unreachable);
                }
                CommandState::InFlight { call: sent, .. } if sent == call => {
                    self.set_state(
                        command_id,
                        CommandState::Unknown {
                            cause: UnknownCause::CallBoundPassed,
                        },
                    );
                }
                CommandState::Staging if stage_step => {
                    self.abandon(command_id, UnknownCause::CallBoundPassed);
                }
                _ => {}
            }
        }
        for command_id in self.stages.expire(now) {
            self.abandon(command_id, UnknownCause::StageAbandoned);
            self.queue_status_for(command_id);
        }
        let mut effects = Vec::new();
        for (command_id, record) in &mut self.commands {
            let due = record.answer_by.is_some_and(|due| now.has_reached(due));
            let unknown = matches!(
                record.state,
                CommandState::Unknown { .. }
                    | CommandState::CheckingStatus { .. }
                    | CommandState::CannotTellYet
                    | CommandState::Unreachable
            );
            if is_prompt(record.action) && due && unknown && !record.text_returned {
                record.text_returned = true;
                effects.push(CommandEffect::ReturnTextToComposer {
                    command_id: *command_id,
                });
            }
        }
        effects
    }

    fn set_state(&mut self, command_id: CommandId, state: CommandState) {
        if let Some(record) = self.commands.get_mut(&command_id) {
            record.state = state;
        }
    }

    fn queue_status_for(&mut self, command_id: CommandId) {
        if let Some(session) = self
            .commands
            .get(&command_id)
            .map(|record| record.session.clone())
        {
            self.queue_status(command_id, session);
        }
    }

    /// Ends a command: its record, queued calls, calls in flight and stage
    /// all go, and its id is remembered.
    fn settle(
        &mut self,
        command_id: CommandId,
        settlement: CommandSettlement,
    ) -> Vec<CommandEffect> {
        let Some(record) = self.commands.remove(&command_id) else {
            return Vec::new();
        };
        self.queue.remove(command_id, |_| true);
        self.calls.retain(|_, call| call.command_id != command_id);
        self.stages.forget(command_id);
        self.settled.push_back(command_id);
        if self.settled.len() > MAX_SETTLED_HISTORY {
            self.settled.pop_front();
        }
        let mut effects = Vec::new();
        let gives_text_back = match &settlement {
            CommandSettlement::OnRecord { state, .. } => state.gives_text_back(),
            CommandSettlement::NotAdmitted
            | CommandSettlement::Refused(_)
            | CommandSettlement::Cancelled => true,
        };
        if is_prompt(record.action) && gives_text_back && !record.text_returned {
            effects.push(CommandEffect::ReturnTextToComposer { command_id });
        }
        effects.push(CommandEffect::Settled {
            command_id,
            settlement,
        });
        effects
    }
}

fn is_prompt(action: HeldAction) -> bool {
    matches!(
        action,
        HeldAction::Taken {
            action: CommandAction::Prompt { .. },
            ..
        }
    )
}

mod command_answer_handling;

mod command_status_questions;

#[cfg(test)]
#[path = "command_call_machine_test.rs"]
mod command_call_machine_test;
