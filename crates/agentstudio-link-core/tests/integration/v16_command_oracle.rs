//! V16's oracle, written from the rules (R42–R44, R49, R50, R62), not from
//! the machine's code. It sees only what crossed the link, the effects, the
//! clock and what the scripted Router (`v16_router_world.rs`) said.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use agentstudio_link_core::{
    CallAnswer, CallStep, CommandAction, CommandEffect, CommandId, CommandSettlement,
    RouterCommandState,
};
use agentstudio_link_core::{LinkInstant, MAX_STATUS_CALLS_PER_COMMAND};
use agentstudio_link_wire::wire_limits::{
    COMMAND_INLINE_MAX_BYTES, STAGE_EXPIRY_LIMIT, STAGE_PIECE_MAX_BYTES,
};
use agentstudio_link_wire::{CommandPriority, RequestId, SessionRef};

use crate::v16_router_world::RouterWorld;

/// True when the rules give a prompt's text back for this ending: refused,
/// not admitted, cancelled, or a receipt proving no effect (a recorded
/// refusal, or a failure before any effect). Written from R43, R44 and
/// R62, apart from the machine's own rule.
pub fn ending_gives_text_back(settlement: &CommandSettlement) -> bool {
    match settlement {
        CommandSettlement::OnRecord { state, .. } => matches!(
            state,
            RouterCommandState::Refused { .. } | RouterCommandState::FailedBeforeEffect
        ),
        CommandSettlement::NotAdmitted
        | CommandSettlement::Refused(_)
        | CommandSettlement::Cancelled => true,
    }
}

/// How the rules say an answer ends its call's command, read from the
/// answer alone (R43, R44, R49): `None` when the answer ends nothing.
pub fn expected_settlement(step: &CallStep, answer: &CallAnswer) -> Option<CommandSettlement> {
    match (step, answer) {
        (
            CallStep::Submit
            | CallStep::Interrupt
            | CallStep::BodyRange
            | CallStep::Status
            | CallStep::StageFinalize { .. },
            CallAnswer::OnRecord { receipt, state },
        ) => Some(CommandSettlement::OnRecord {
            receipt: *receipt,
            state: state.clone(),
        }),
        (CallStep::Status, CallAnswer::NotAdmitted) => Some(CommandSettlement::NotAdmitted),
        (CallStep::StageCancel { .. }, CallAnswer::StageCancelled) => {
            Some(CommandSettlement::Cancelled)
        }
        (
            CallStep::Submit
            | CallStep::Interrupt
            | CallStep::BodyRange
            | CallStep::StageBegin { .. },
            CallAnswer::Refused(reason),
        ) => Some(CommandSettlement::Refused(*reason)),
        _ => None,
    }
}

/// One call the oracle saw go up the link.
#[derive(Clone, Debug)]
pub struct SeenCall {
    pub command_id: CommandId,
    pub step: CallStep,
    pub deadline: LinkInstant,
    pub timed_out: bool,
    /// A status question evicted because its command already held
    /// `MAX_STATUS_CALLS_PER_COMMAND` of them when a newer one was asked:
    /// only then may its answer be refused as an unknown call. Asking again
    /// alone never discards an earlier question (R43).
    pub evicted: bool,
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
    /// When each stage the Router opened expires: its expiry from begin's
    /// answer, never past the ceiling (A36).
    stage_expiry: BTreeMap<CommandId, LinkInstant>,
    /// Stages that expired while still staging: each is owed one status
    /// question, observed as a call before it counts (R43, R50).
    pub expiry_status_owed: BTreeSet<CommandId>,
}

impl CommandOracle {
    pub fn sent_any(&self, command_id: CommandId) -> bool {
        self.sent.iter().any(|(sent, _)| *sent == command_id)
    }

    /// Begin was answered "staging" at `now`: the stage expires at the
    /// Router's expiry, never past the ceiling (A36).
    pub fn observe_stage_opened(
        &mut self,
        command_id: CommandId,
        expires_in: Duration,
        now: LinkInstant,
    ) {
        self.stage_expiry
            .insert(command_id, now.after(expires_in.min(STAGE_EXPIRY_LIMIT)));
    }

    /// The clock reached `now`: every stage still staging (opened, not
    /// stopped, finalize not sent, fate not unknown, not ended) whose expiry
    /// has come stops, its room is released, and it is owed a status
    /// question. Returns those stages. Call after `observe_clock`.
    pub fn observe_stage_expiry(&mut self, now: LinkInstant) -> Vec<CommandId> {
        let expired: Vec<CommandId> = self
            .stage_expiry
            .iter()
            .filter(|(command_id, expires_at)| {
                now.has_reached(**expires_at)
                    && !self.settled.contains_key(command_id)
                    && !self.unknown_ever.contains(command_id)
                    && !self.stopped_stages.contains(command_id)
                    && !self.sent_step(**command_id, SendKey::Finalize)
            })
            .map(|(command_id, _)| *command_id)
            .collect();
        for command_id in &expired {
            self.stage_expiry.remove(command_id);
            self.unknown_ever.insert(*command_id);
            self.urgent_waiting.insert(*command_id);
            self.expiry_status_owed.insert(*command_id);
        }
        expired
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
        if *step == CallStep::Status {
            // Earlier questions stay answerable; only past the cap is the
            // oldest one kept evicted.
            let kept: Vec<RequestId> = self
                .in_flight
                .iter()
                .filter(|(_, older)| {
                    older.command_id == command_id
                        && older.step == CallStep::Status
                        && !older.evicted
                })
                .map(|(asked, _)| *asked)
                .collect();
            if kept.len() >= MAX_STATUS_CALLS_PER_COMMAND
                && let Some(oldest) = kept.first().and_then(|asked| self.in_flight.get_mut(asked))
            {
                oldest.evicted = true;
            }
        }
        self.in_flight.insert(
            call,
            SeenCall {
                command_id,
                step: step.clone(),
                deadline,
                timed_out: false,
                evicted: false,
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
    /// unknown. Every call past its bound, a status question included, stays
    /// on the link, so its late answer is still delivered (R43, R44).
    pub fn observe_clock(&mut self, now: LinkInstant) {
        for seen in self.in_flight.values_mut() {
            if !seen.timed_out && now.has_reached(seen.deadline) {
                seen.timed_out = true;
                if seen.step != CallStep::Status {
                    self.unknown_ever.insert(seen.command_id);
                }
            }
        }
    }

    /// The command ends exactly as the answer says, read from the answer
    /// alone: the same settlement (a receipt's number and Router state
    /// included), and a prompt's text comes back only for an ending that
    /// gives it back (R43, R44, R62). An answer that ends nothing settles
    /// nothing and gives no text.
    pub fn check_answer_effects(
        &self,
        seen: &SeenCall,
        answer: &CallAnswer,
        effects: &[CommandEffect],
        text_back_before: bool,
    ) {
        let command_id = seen.command_id;
        let settled: Vec<&CommandSettlement> = effects
            .iter()
            .filter_map(|effect| match effect {
                CommandEffect::Settled {
                    command_id: ended,
                    settlement,
                } if *ended == command_id => Some(settlement),
                _ => None,
            })
            .collect();
        let expected = expected_settlement(&seen.step, answer);
        assert_eq!(
            settled,
            expected.iter().collect::<Vec<_>>(),
            "{answer:?} to {:?} must end the command as the answer says",
            seen.step
        );
        let text_back = effects.contains(&CommandEffect::ReturnTextToComposer { command_id });
        let gives_text = expected.as_ref().is_some_and(ending_gives_text_back);
        assert_eq!(
            text_back,
            gives_text && self.is_prompt(command_id) && !text_back_before,
            "text back must follow only a refusal, a retirement, a cancel or a no-effect receipt"
        );
    }

    /// What an answer leaves known: a stage opened by "staging", or a fate
    /// made unknown by an answer that proves nothing.
    pub fn observe_answer(&mut self, seen: &SeenCall, answer: &CallAnswer, now: LinkInstant) {
        let command_id = seen.command_id;
        if let (CallStep::StageBegin { .. }, CallAnswer::Staging { expires_in, .. }) =
            (&seen.step, answer)
        {
            self.observe_stage_opened(command_id, *expires_in, now);
        }
        let fate_unknown = matches!(
            (&seen.step, answer),
            (
                CallStep::Submit
                    | CallStep::Interrupt
                    | CallStep::BodyRange
                    | CallStep::StageBegin { .. },
                CallAnswer::Unavailable,
            ) | (
                CallStep::StagePiece { .. }
                    | CallStep::StageFinalize { .. }
                    | CallStep::StageCancel { .. },
                CallAnswer::Refused(_) | CallAnswer::Unavailable,
            )
        );
        if fate_unknown && !self.settled.contains_key(&command_id) {
            self.unknown_ever.insert(command_id);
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
                        CommandSettlement::OnRecord { receipt, .. } => {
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
                    if ending_gives_text_back(settlement) && self.is_prompt(*command_id) {
                        assert!(
                            self.text_returned.contains(command_id),
                            "a refused, retired or cancelled prompt's text stayed away"
                        );
                    }
                    assert!(
                        self.settled
                            .insert(*command_id, settlement.clone())
                            .is_none(),
                        "settled twice"
                    );
                    self.urgent_waiting.remove(command_id);
                    self.dropped_unasked.remove(command_id);
                    self.expiry_status_owed.remove(command_id);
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
