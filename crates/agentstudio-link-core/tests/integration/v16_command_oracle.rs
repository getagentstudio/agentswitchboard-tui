//! V16's independent side: a scripted Router that stays consistent with
//! itself (it admits a request at most once, never admits one it retired
//! or cancelled, and answers status from what it holds), and an oracle
//! written from the rules (R42–R44, R49, R50), not from the machine's code.
//! The oracle sees only what crossed the link, the effects and the clock.

use std::collections::{BTreeMap, BTreeSet};

use agentstudio_link_core::LinkInstant;
use agentstudio_link_core::{CallStep, CommandAction, CommandEffect, CommandId, CommandSettlement};
use agentstudio_link_wire::wire_limits::{COMMAND_INLINE_MAX_BYTES, STAGE_PIECE_MAX_BYTES};
use agentstudio_link_wire::{CommandPriority, EventNumber, RequestId, SessionRef};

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
}

/// One call the oracle saw go up the link.
#[derive(Clone, Debug)]
pub struct SeenCall {
    pub command_id: CommandId,
    pub step: CallStep,
    pub deadline: LinkInstant,
    pub timed_out: bool,
}

/// Which send a step is: a status question may repeat, nothing else may.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum SendKey {
    Inline,
    Begin,
    Piece(u32),
    Finalize,
    Cancel,
}

fn send_key(step: &CallStep) -> Option<SendKey> {
    match step {
        CallStep::Submit | CallStep::Interrupt | CallStep::BodyRange => Some(SendKey::Inline),
        CallStep::Status => None,
        CallStep::StageBegin { .. } => Some(SendKey::Begin),
        CallStep::StagePiece { stage_seq, .. } => Some(SendKey::Piece(*stage_seq)),
        CallStep::StageFinalize { .. } => Some(SendKey::Finalize),
        CallStep::StageCancel { .. } => Some(SendKey::Cancel),
    }
}

/// What the rules say, kept from the outside.
#[derive(Debug, Default)]
pub struct CommandOracle {
    pub actions: BTreeMap<CommandId, (SessionRef, CommandAction)>,
    sent: BTreeSet<(CommandId, SendKey)>,
    /// Fate unknown at some point: never sent again (R42).
    pub unknown_ever: BTreeSet<CommandId>,
    /// Cut by a drop, not yet asked about on a new connection.
    pub dropped_unasked: BTreeSet<CommandId>,
    /// The bound of the last call sent for each command (A17).
    pub last_send_deadline: BTreeMap<CommandId, LinkInstant>,
    pub text_returned: BTreeSet<CommandId>,
    pub settled: BTreeMap<CommandId, CommandSettlement>,
    /// Rank-1 calls a person or a reconnect is owed (R49).
    pub urgent_waiting: BTreeSet<CommandId>,
    /// Next piece expected per staged command: sequence and offset.
    piece_progress: BTreeMap<CommandId, (u32, usize)>,
    /// Stages a stop reached before finalize: no piece or finalize after.
    pub stopped_stages: BTreeSet<CommandId>,
    pub in_flight: BTreeMap<RequestId, SeenCall>,
}

impl CommandOracle {
    pub fn sent_any(&self, command_id: CommandId) -> bool {
        self.sent.iter().any(|(sent, _)| *sent == command_id)
    }

    fn sent_step(&self, command_id: CommandId, key: SendKey) -> bool {
        self.sent.contains(&(command_id, key))
    }

    pub fn is_prompt(&self, command_id: CommandId) -> bool {
        matches!(
            self.actions.get(&command_id),
            Some((_, CommandAction::Prompt { .. }))
        )
    }

    fn body_bytes(&self, command_id: CommandId) -> usize {
        match self.actions.get(&command_id) {
            Some((_, CommandAction::Prompt { body_bytes })) => *body_bytes,
            _ => 0,
        }
    }

    /// Staged prompts on `session` whose finalize has not left: a stop
    /// cancels them (R49).
    pub fn stop_reaches(&mut self, session: &SessionRef) {
        let reached: Vec<CommandId> = self
            .actions
            .iter()
            .filter(|(command_id, (on, action))| {
                on == session
                    && matches!(action, CommandAction::Prompt { body_bytes } if *body_bytes > COMMAND_INLINE_MAX_BYTES)
                    && !self.settled.contains_key(command_id)
                    && !self.sent_step(**command_id, SendKey::Finalize)
            })
            .map(|(command_id, _)| *command_id)
            .collect();
        self.stopped_stages.extend(reached);
    }

    /// Checks one call taken from the machine, then records it.
    pub fn observe_call(
        &mut self,
        call: RequestId,
        command_id: CommandId,
        step: &CallStep,
        deadline: LinkInstant,
    ) {
        assert!(
            !self.settled.contains_key(&command_id),
            "a call for an ended command"
        );
        if !self.urgent_waiting.is_empty() {
            assert_eq!(
                step.priority(),
                CommandPriority::Urgent,
                "an interrupt or status question was waiting behind {step:?}"
            );
        }
        if step.priority() == CommandPriority::Urgent {
            self.urgent_waiting.remove(&command_id);
        }
        if let Some(key) = send_key(step) {
            assert!(
                !self.unknown_ever.contains(&command_id),
                "a command whose fate was unknown sent {step:?} again"
            );
            assert!(
                self.sent.insert((command_id, key)),
                "{step:?} of {command_id:?} sent twice"
            );
            self.last_send_deadline.insert(command_id, deadline);
        } else {
            self.dropped_unasked.remove(&command_id);
        }
        let body_bytes = self.body_bytes(command_id);
        match step {
            CallStep::Submit => assert!((1..=COMMAND_INLINE_MAX_BYTES).contains(&body_bytes)),
            CallStep::StageBegin { body_bytes: begun } => {
                assert_eq!(*begun, body_bytes);
                assert!(
                    body_bytes > COMMAND_INLINE_MAX_BYTES,
                    "inline sent in pieces"
                );
            }
            CallStep::StagePiece {
                stage_seq,
                offset,
                len,
                ..
            } => {
                assert!(
                    !self.stopped_stages.contains(&command_id),
                    "a piece after a stop"
                );
                let expected = self.piece_progress.entry(command_id).or_insert((0, 0));
                assert_eq!((*stage_seq, *offset), *expected, "pieces in order, no gap");
                assert!(
                    (1..=STAGE_PIECE_MAX_BYTES).contains(len),
                    "piece of {len} bytes"
                );
                *expected = (stage_seq + 1, offset + len);
                assert!(expected.1 <= body_bytes);
            }
            CallStep::StageFinalize { .. } => {
                assert!(
                    !self.stopped_stages.contains(&command_id),
                    "finalize after a stop"
                );
                let sent = self
                    .piece_progress
                    .get(&command_id)
                    .map_or(0, |(_, sent)| *sent);
                assert_eq!(sent, body_bytes, "finalize before every piece");
            }
            CallStep::Interrupt
            | CallStep::BodyRange
            | CallStep::Status
            | CallStep::StageCancel { .. } => {}
        }
        self.in_flight.insert(
            call,
            SeenCall {
                command_id,
                step: step.clone(),
                deadline,
                timed_out: false,
            },
        );
    }

    /// The link dropped: every command with a send behind it and no end is
    /// cut, and owed a status question on the next connection.
    pub fn observe_drop(&mut self) {
        self.in_flight.clear();
        let cut: Vec<CommandId> = self
            .actions
            .keys()
            .filter(|command_id| {
                !self.settled.contains_key(command_id) && self.sent_any(**command_id)
            })
            .copied()
            .collect();
        for command_id in cut {
            self.unknown_ever.insert(command_id);
            self.dropped_unasked.insert(command_id);
        }
    }

    /// A new connection owes a status question to every command whose fate
    /// is unknown and not yet ended (R42).
    pub fn observe_reconnect(&mut self) {
        let owed: Vec<CommandId> = self
            .unknown_ever
            .iter()
            .filter(|command_id| !self.settled.contains_key(command_id))
            .copied()
            .collect();
        self.urgent_waiting.extend(owed);
    }

    /// The clock reached `now`: sends past their bound leave their command
    /// unknown; a status question past its bound is gone.
    pub fn observe_clock(&mut self, now: LinkInstant) {
        let mut timed_out_status = Vec::new();
        for (call, seen) in &mut self.in_flight {
            if !seen.timed_out && now.has_reached(seen.deadline) {
                seen.timed_out = true;
                if seen.step == CallStep::Status {
                    timed_out_status.push(*call);
                } else {
                    self.unknown_ever.insert(seen.command_id);
                }
            }
        }
        for call in timed_out_status {
            self.in_flight.remove(&call);
        }
    }

    /// Checks effects against the rules and the Router's truth.
    pub fn observe_effects(&mut self, effects: &[CommandEffect], world: &RouterWorld) {
        for effect in effects {
            match effect {
                CommandEffect::ReturnTextToComposer { command_id } => {
                    assert!(self.is_prompt(*command_id), "text back for a non-prompt");
                    assert!(
                        self.text_returned.insert(*command_id),
                        "text came back twice"
                    );
                }
                CommandEffect::CancelOpenStages { .. } => {}
                CommandEffect::Settled {
                    command_id,
                    settlement,
                } => {
                    match settlement {
                        CommandSettlement::OnRecord { receipt } => {
                            assert_eq!(world.receipt(*command_id), Some(*receipt), "on record");
                        }
                        CommandSettlement::NotAdmitted => {
                            assert_eq!(world.receipt(*command_id), None, "not admitted");
                        }
                        CommandSettlement::Cancelled => assert!(
                            world.was_cancelled(*command_id) || !self.sent_any(*command_id),
                            "cancelled without the Router cancelling it"
                        ),
                        CommandSettlement::Refused(_) => {}
                    }
                    let gives_text = !matches!(settlement, CommandSettlement::OnRecord { .. });
                    if gives_text && self.is_prompt(*command_id) {
                        assert!(
                            self.text_returned.contains(command_id),
                            "a refused, retired or cancelled prompt's text stayed away"
                        );
                    }
                    assert!(
                        self.settled.insert(*command_id, *settlement).is_none(),
                        "settled twice"
                    );
                    self.urgent_waiting.remove(command_id);
                    self.dropped_unasked.remove(command_id);
                    self.in_flight
                        .retain(|_, seen| seen.command_id != *command_id);
                }
            }
        }
    }

    /// R44: a prompt cut or past its bound, still not ended, has its text
    /// back once its last call's bound has come.
    pub fn assert_text_due_came_back(&self, now: LinkInstant) {
        for command_id in &self.unknown_ever {
            let due = self
                .last_send_deadline
                .get(command_id)
                .is_some_and(|deadline| now.has_reached(*deadline));
            if self.is_prompt(*command_id) && due && !self.settled.contains_key(command_id) {
                assert!(
                    self.text_returned.contains(command_id),
                    "{command_id:?}: fate unknown at the bound, text not returned"
                );
            }
        }
    }
}
