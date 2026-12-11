//! The gateway's one owner of the commands it drives over the link (M4, gw/DEL-05): the pure
//! command machine (`CommandCallMachine`), the request bytes and prompt bodies it sends from,
//! and the clock it is ticked on. Held by the link source.
//!
//! - A command is saved under its lasting id before anything is sent; each of its steps goes
//!   up at most once, on the connection admitting reads now, and nothing is ever sent again
//!   (R42). A lost connection leaves every command with a call on it unknown; the next one asks
//!   what happened, which is a question, never a send.
//! - At most `UPWARD_STREAM_SLOTS` calls are on the link at once, and the last slot is kept
//!   for a stop or a status question (R49).
//! - A prompt too large for one call is sent as begin, pieces cut on its characters, and
//!   finalize (R50); its body is held here only until the command ends.
//! - Every call is bounded (A17): the machine gives a prompt's text back when its call passes
//!   the bound unanswered (R44).
//!
//! Commands, link outputs and clock ticks all go through one lock; nothing awaits under it.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use agentstudio_gateway_contract::session_command_wire::CommandNotTakenReason;
use agentstudio_link_core::{
    CallStep, CommandAction, CommandCallMachine, CommandEffect, CommandId, ContentFingerprint,
    MAX_SETTLED_HISTORY, OutboundCall, StagePiecePlan, StatusAskRefusal,
};
use agentstudio_link_quiche::{GatewayCommand, GatewayOutput, LinkClock};
use agentstudio_link_wire::wire_limits::{COMMAND_INLINE_MAX_BYTES, UPWARD_STREAM_SLOTS};
use agentstudio_link_wire::{
    CommandArguments, CommandCall, CommandCallKind, CommandPiece, CommandPriority,
    ConnectionNumber, RequestId, SessionRef as LinkSessionRef, StagePieceBytes,
};
use serde_json::{Map, Value};
use tokio::sync::{Notify, watch};
use uuid::Uuid;

use super::link_command_views::{
    CommandView, DrivingTool, not_taken_reason, settled_outcome, state_outcome,
};
use super::link_session_source::LinkCommands;
use super::router_command_replies::{failed_call_answer, read_reply};
use crate::session::command_requests::{
    DrivingKind, DrivingRequest, stage_arguments, stage_manifest, status_arguments,
};

const MIB: usize = 1024 * 1024;
/// The room the gateway reserves for prompts sent in pieces at once (A34, a candidate until
/// measured): two of the largest prompts the waiting list holds (A18).
pub(crate) const STAGE_BUDGET_BYTES: usize = 8 * MIB;
/// The most request and body bytes held for commands not yet ended, staged bodies included.
pub(crate) const HELD_COMMAND_BYTES: usize = 16 * MIB;
/// How often the machine's clock is moved while a command is live: its bounds are seen
/// within this of passing.
const TICK: Duration = Duration::from_millis(250);

/// What one live command holds here until it ends.
struct HeldCommand {
    session: LinkSessionRef,
    tool: DrivingTool,
    /// The request's digest: a repeat with another request is refused (R42). `None` for a
    /// command only asked about here, whose request this gateway never held: any request
    /// repeating its id is refused.
    fingerprint: Option<ContentFingerprint>,
    inline_arguments: Vec<u8>,
    /// The begin manifest and the body, for a prompt sent in pieces.
    staged: Option<(Vec<u8>, Arc<str>)>,
    /// The prompt's text, given back to the composer when the machine says so (R44).
    prompt_text: Option<Arc<str>>,
    text_returned: bool,
    router_reply: Option<Value>,
    view: watch::Sender<CommandView>,
}

impl HeldCommand {
    fn bytes(&self) -> usize {
        self.inline_arguments.len()
            + self
                .staged
                .as_ref()
                .map_or(0, |(manifest, body)| manifest.len() + body.len())
    }
}

struct OwnerState {
    machine: CommandCallMachine,
    /// The connection admitting reads now, when the link is up.
    connection: Option<ConnectionNumber>,
    /// The newest connection lost: only a newer one brings the link up again.
    lost: Option<ConnectionNumber>,
    held: BTreeMap<CommandId, HeldCommand>,
    held_bytes: usize,
    /// Calls on the link now, by the link's number for each.
    calls: BTreeMap<RequestId, (CommandId, CallStep)>,
    /// Ended commands, newest last: a repeat of one answers its ending again.
    settled: VecDeque<(CommandId, Option<ContentFingerprint>, CommandView)>,
}

pub(crate) struct LinkCommandOwner {
    state: Mutex<OwnerState>,
    clock: Arc<dyn LinkClock>,
    send: LinkCommands,
    live: Notify,
}

impl LinkCommandOwner {
    /// An owner sending on `send`, ticked on `clock`; `connection` is the connection admitting
    /// reads when it is made, if any. Call inside a Tokio runtime: it starts its ticker.
    pub(crate) fn start(
        send: LinkCommands,
        clock: Arc<dyn LinkClock>,
        connection: Option<ConnectionNumber>,
    ) -> Arc<Self> {
        let mut machine = CommandCallMachine::new(STAGE_BUDGET_BYTES);
        if connection.is_some() {
            machine.connection_up();
        }
        let owner = Arc::new(Self {
            state: Mutex::new(OwnerState {
                machine,
                connection,
                lost: None,
                held: BTreeMap::new(),
                held_bytes: 0,
                calls: BTreeMap::new(),
                settled: VecDeque::new(),
            }),
            clock,
            send,
            live: Notify::new(),
        });
        tokio::spawn(tick_while_live(Arc::downgrade(&owner)));
        owner
    }

    fn lock(&self) -> MutexGuard<'_, OwnerState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn clock(&self) -> &dyn LinkClock {
        &*self.clock
    }

    /// Takes one command and returns the view its call waits on.
    pub(crate) fn submit(
        &self,
        session: LinkSessionRef,
        request: DrivingRequest,
        raw_request: &Map<String, Value>,
        tool: DrivingTool,
    ) -> watch::Receiver<CommandView> {
        let mut state = self.lock();
        let command_id = CommandId(request.command_id);
        let fingerprint = ContentFingerprint(request.fingerprint);
        if let Some((_, settled_print, view)) = state
            .settled
            .iter()
            .find(|(settled, _, _)| *settled == command_id)
        {
            let view = if *settled_print == Some(fingerprint) {
                view.clone()
            } else {
                CommandView::not_taken(CommandNotTakenReason::ConflictingContent)
            };
            return watch::channel(view).1;
        }
        if let Some(held) = state.held.get(&command_id) {
            // The same id: harmless with the same request, which sends nothing more.
            return if held.fingerprint == Some(fingerprint) {
                held.view.subscribe()
            } else {
                watch::channel(CommandView::not_taken(
                    CommandNotTakenReason::ConflictingContent,
                ))
                .1
            };
        }
        let prompt = match &request.kind {
            DrivingKind::Prompt(prompt) => Some(prompt.clone()),
            DrivingKind::Interrupt | DrivingKind::Other => None,
        };
        // The encoded request alone decides whether it goes in pieces (A19).
        let request_bytes = request.inline_arguments.len();
        let inline = request_bytes <= COMMAND_INLINE_MAX_BYTES;
        let staged_text = prompt
            .as_ref()
            .and_then(|prompt| prompt.text.clone())
            .filter(|_| !inline);
        let staged = match (&prompt, &staged_text) {
            (Some(prompt), Some(text)) => Some((
                stage_manifest(raw_request, prompt, text),
                Arc::<str>::from(text.as_str()),
            )),
            _ => None,
        };
        let inline_arguments = if staged.is_some() {
            Vec::new()
        } else {
            request.inline_arguments
        };
        let held = HeldCommand {
            session: session.clone(),
            tool,
            fingerprint: Some(fingerprint),
            inline_arguments,
            staged,
            prompt_text: prompt
                .as_ref()
                .and_then(|prompt| prompt.text.as_deref())
                .map(Arc::<str>::from),
            text_returned: false,
            router_reply: None,
            view: watch::channel(CommandView::waiting()).0,
        };
        if state.held_bytes + held.bytes() > HELD_COMMAND_BYTES {
            // Checked before the machine takes it: nothing is saved or sent.
            return watch::channel(CommandView::not_taken(CommandNotTakenReason::NoRoom)).1;
        }
        let inline_len = held.inline_arguments.len();
        let taken = match (&request.kind, tool, &staged_text) {
            (_, DrivingTool::BodyRange, _) if inline => {
                state
                    .machine
                    .submit(command_id, session, CommandAction::BodyRange, fingerprint)
            }
            (DrivingKind::Interrupt, DrivingTool::Command, _) if inline => {
                state
                    .machine
                    .submit(command_id, session, CommandAction::Interrupt, fingerprint)
            }
            (_, DrivingTool::Command, None) if inline => state.machine.submit(
                command_id,
                session,
                CommandAction::Prompt {
                    body_bytes: inline_len,
                },
                fingerprint,
            ),
            (DrivingKind::Prompt(_), DrivingTool::Command, Some(text)) => {
                state.machine.submit_staged(
                    command_id,
                    session,
                    StagePiecePlan::for_text(text),
                    request_bytes,
                    fingerprint,
                )
            }
            _ => {
                return watch::channel(CommandView::not_taken(CommandNotTakenReason::BadRequest)).1;
            }
        };
        let effects = match taken {
            Ok(effects) => effects,
            Err(refusal) => {
                return watch::channel(CommandView::not_taken(not_taken_reason(refusal))).1;
            }
        };
        let waiting = held.view.subscribe();
        state.held_bytes += held.bytes();
        state.held.insert(command_id, held);
        self.after_change(&mut state, effects);
        self.live.notify_one();
        waiting
    }

    /// Asks what happened to a command on `session` whose fate is unknown, and returns the view
    /// its call waits on; a command that ended here answers its ending. A command this gateway
    /// does not hold (it restarted, or forgot the ending) is asked about all the same: its one
    /// call is the status question, and nothing of its action is ever sent (R42, R43).
    pub(crate) fn ask_status(
        &self,
        session: LinkSessionRef,
        command_id: Uuid,
    ) -> watch::Receiver<CommandView> {
        let mut state = self.lock();
        let command_id = CommandId(command_id);
        if let Some((_, _, view)) = state
            .settled
            .iter()
            .find(|(settled, _, _)| *settled == command_id)
        {
            return watch::channel(view.clone()).1;
        }
        if let Some(held) = state.held.get(&command_id) {
            let waiting = held.view.subscribe();
            // A command not unknown is already on its way: asking changes nothing.
            let _ = state.machine.ask_status(command_id);
            self.after_change(&mut state, Vec::new());
            return waiting;
        }
        match state.machine.ask_status_of(command_id, session.clone()) {
            Ok(()) => {}
            Err(StatusAskRefusal::TooManyCommands | StatusAskRefusal::TooManyStatusQuestions) => {
                return watch::channel(CommandView::not_taken(CommandNotTakenReason::NoRoom)).1;
            }
            Err(StatusAskRefusal::UnknownCommand | StatusAskRefusal::NotUnknown) => {
                return watch::channel(CommandView::unknown_command()).1;
            }
        }
        let held = HeldCommand {
            session,
            tool: DrivingTool::Command,
            fingerprint: None,
            inline_arguments: Vec::new(),
            staged: None,
            prompt_text: None,
            text_returned: false,
            router_reply: None,
            view: watch::channel(CommandView::waiting()).0,
        };
        let waiting = held.view.subscribe();
        state.held.insert(command_id, held);
        self.after_change(&mut state, Vec::new());
        self.live.notify_one();
        waiting
    }

    /// One output of the link: a connection coming up or lost, or a call's reply or failure.
    pub(crate) fn on_output(&self, output: &GatewayOutput) {
        let mut state = self.lock();
        let now = self.clock.now();
        let answered = match output {
            GatewayOutput::ConnectionLost { connection } => {
                if state.connection == Some(*connection) {
                    state.connection = None;
                    state.machine.connection_lost();
                    state.calls.clear();
                }
                state.lost = state.lost.max(Some(*connection));
                None
            }
            GatewayOutput::WorkspaceTicketAccepted { connection, .. }
                if state.connection.is_none()
                    && state.lost.is_none_or(|lost| *connection > lost) =>
            {
                state.connection = Some(*connection);
                state.machine.connection_up();
                None
            }
            GatewayOutput::CommandReply { connection, reply }
                if state.connection == Some(*connection) =>
            {
                state
                    .calls
                    .remove(&reply.request_id)
                    .map(|(command_id, step)| {
                        let read = read_reply(&step, &reply.outcome, self.clock.now_unix_ms());
                        (reply.request_id, command_id, read.answer, read.router_reply)
                    })
            }
            GatewayOutput::CommandStreamFailed {
                connection,
                request,
                failure,
            } if state.connection == Some(*connection) => state
                .calls
                .remove(request)
                .map(|(command_id, _)| (*request, command_id, failed_call_answer(*failure), None)),
            _ => None,
        };
        let mut effects = Vec::new();
        if let Some((call, command_id, answer, router_reply)) = answered {
            if let (Some(held), Some(router_reply)) =
                (state.held.get_mut(&command_id), router_reply)
            {
                held.router_reply = Some(router_reply);
            }
            // An answer that does not fit its call changes nothing (the machine's rule).
            effects = state
                .machine
                .on_answer(call, answer, now)
                .unwrap_or_default();
        }
        self.after_change(&mut state, effects);
    }

    /// The clock moved: bounds and expiries are seen. Returns whether a command is live.
    pub(crate) fn tick_now(&self) -> bool {
        let mut state = self.lock();
        let effects = state.machine.tick(self.clock.now());
        self.after_change(&mut state, effects);
        state.machine.live_commands() > 0
    }

    /// After any change: the effects applied, calls sent while a slot is free, every view
    /// brought up to date.
    fn after_change(&self, state: &mut OwnerState, effects: Vec<CommandEffect>) {
        self.apply(state, effects);
        let sent = self.send_calls(state);
        self.apply(state, sent);
        for (command_id, held) in &state.held {
            if let Some(machine_state) = state.machine.state(*command_id) {
                let outcome = state_outcome(machine_state);
                let returned_text = held
                    .text_returned
                    .then(|| held.prompt_text.as_deref().map(str::to_owned))
                    .flatten();
                held.view.send_if_modified(|view| {
                    let changed = view.outcome != outcome
                        || view.returned_text != returned_text
                        || view.router_reply != held.router_reply;
                    view.outcome = outcome.clone();
                    view.returned_text = returned_text.clone();
                    view.router_reply = held.router_reply.clone();
                    changed
                });
            }
        }
    }

    fn apply(&self, state: &mut OwnerState, effects: Vec<CommandEffect>) {
        for effect in effects {
            match effect {
                CommandEffect::ReturnTextToComposer { command_id } => {
                    if let Some(held) = state.held.get_mut(&command_id) {
                        held.text_returned = true;
                    }
                }
                CommandEffect::Settled {
                    command_id,
                    settlement,
                } => {
                    self.retire_calls_of(state, command_id);
                    let Some(held) = state.held.remove(&command_id) else {
                        continue;
                    };
                    state.held_bytes -= held.bytes();
                    let view = CommandView {
                        outcome: settled_outcome(settlement, held.tool),
                        returned_text: held
                            .text_returned
                            .then(|| held.prompt_text.as_deref().map(str::to_owned))
                            .flatten(),
                        router_reply: held.router_reply,
                        settled: true,
                    };
                    held.view.send_replace(view.clone());
                    state
                        .settled
                        .push_back((command_id, held.fingerprint, view));
                    if state.settled.len() > MAX_SETTLED_HISTORY {
                        state.settled.pop_front();
                    }
                }
                CommandEffect::CancelOpenStages { .. } => {}
            }
        }
    }

    /// An ended command's calls still on the link (one past its bound, answered by a status
    /// question instead) are let go there, as the machine let go of them: their slots come back
    /// and a late answer finds nothing. Nothing is sent again (R42, R49).
    fn retire_calls_of(&self, state: &mut OwnerState, command_id: CommandId) {
        let retired: Vec<RequestId> = state
            .calls
            .iter()
            .filter(|(_, (owner, _))| *owner == command_id)
            .map(|(request, _)| *request)
            .collect();
        for request in retired {
            state.calls.remove(&request);
            if let Some(connection) = state.connection {
                (self.send)(GatewayCommand::RetireCommandCall {
                    connection,
                    request,
                });
            }
        }
    }

    /// Sends calls while the link is up and a slot is free: the last slot only to rank 1.
    fn send_calls(&self, state: &mut OwnerState) -> Vec<CommandEffect> {
        let mut effects = Vec::new();
        let Some(connection) = state.connection else {
            return effects;
        };
        loop {
            let on_link = state.calls.len();
            let urgent_next = state.machine.next_call_priority() == Some(CommandPriority::Urgent);
            if on_link >= UPWARD_STREAM_SLOTS
                || (on_link + 1 == UPWARD_STREAM_SLOTS && !urgent_next)
            {
                return effects;
            }
            let now = self.clock.now();
            let Some(outbound) = state.machine.next_call(now) else {
                return effects;
            };
            let command = state
                .held
                .get(&outbound.command_id)
                .and_then(|held| outbound_command(connection, &outbound, held));
            match command {
                Some(command) => {
                    state
                        .calls
                        .insert(outbound.call, (outbound.command_id, outbound.step));
                    (self.send)(command);
                }
                // Nothing can be made of it to send: refused here, before anything left.
                None => effects.extend(
                    state
                        .machine
                        .on_answer(
                            outbound.call,
                            agentstudio_link_core::CallAnswer::Refused(
                                agentstudio_link_wire::CommandRefusalReason::BadRequest,
                            ),
                            now,
                        )
                        .unwrap_or_default(),
                ),
            }
        }
    }
}

/// The link command for one outbound call, from what its command holds.
fn outbound_command(
    connection: ConnectionNumber,
    outbound: &OutboundCall,
    held: &HeldCommand,
) -> Option<GatewayCommand> {
    let (kind, arguments) = match &outbound.step {
        CallStep::Submit => (CommandCallKind::Submit, held.inline_arguments.clone()),
        CallStep::Interrupt => (CommandCallKind::Interrupt, held.inline_arguments.clone()),
        CallStep::BodyRange => (CommandCallKind::BodyRange, held.inline_arguments.clone()),
        CallStep::Status => (
            CommandCallKind::Status,
            status_arguments(outbound.command_id.0),
        ),
        CallStep::StageBegin { .. } => {
            (CommandCallKind::StageBegin, held.staged.as_ref()?.0.clone())
        }
        CallStep::StageFinalize { stage_id } => {
            (CommandCallKind::StageFinalize, stage_arguments(stage_id))
        }
        CallStep::StageCancel { stage_id } => {
            (CommandCallKind::StageCancel, stage_arguments(stage_id))
        }
        CallStep::StagePiece {
            stage_id,
            stage_seq,
            offset,
            len,
        } => {
            let body = &held.staged.as_ref()?.1;
            let piece = body.as_bytes().get(*offset..offset + len)?.to_vec();
            return Some(GatewayCommand::SendCommandPiece {
                connection,
                piece: CommandPiece {
                    request_id: outbound.call,
                    session: outbound.session.clone(),
                    stage_id: stage_id.clone(),
                    stage_seq: *stage_seq,
                    payload: StagePieceBytes::new(piece)?,
                },
            });
        }
    };
    Some(GatewayCommand::SendCommandCall {
        connection,
        call: CommandCall {
            request_id: outbound.call,
            session: held.session.clone(),
            kind,
            arguments: CommandArguments::new(arguments)?,
        },
    })
}

/// Moves the machine's clock while any command is live; sleeps on `live` otherwise.
async fn tick_while_live(owner: std::sync::Weak<LinkCommandOwner>) {
    loop {
        let Some(strong) = owner.upgrade() else {
            return;
        };
        let live = strong.tick_now();
        let wait = if live {
            let at = strong.clock.now().after(TICK);
            strong.clock.sleep_until(at)
        } else {
            let notified = Arc::clone(&strong);
            Box::pin(async move { notified.live.notified().await })
        };
        drop(strong);
        wait.await;
    }
}

#[cfg(test)]
#[path = "link_command_owner_test.rs"]
mod tests;
