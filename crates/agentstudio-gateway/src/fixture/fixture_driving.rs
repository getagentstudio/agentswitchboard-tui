//! The fixture's driving tools (M4): no Router and no link, so every command is decided at
//! once, as the Router would decide one it admitted. A prompt joins the fixture's history as
//! a user message and a stop, rename, fork or queue change as a notice, each at the next event
//! number, which is the command's receipt; observers see it live. A repeat of a command's id
//! with the same request answers its saved answer, and with another request is not taken
//! (R42); a status question answers the saved answer, or that no such command exists. A body
//! range read finds no body. A child of `fixture_session_source`, so it appends to the
//! fixture's own history.
//!
//! As the Router does (R48, R57): a queued prompt waits in the session's waiting list at
//! version 1 until it is sent now (it then joins the history), deleted or pulled back, each
//! naming the entry and its version, and refused for an unknown entry or another version; a
//! fork makes a new session on the fixture endpoint holding the parent's history, which every
//! read and drive of the fixture then serves under its own id.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use agentstudio_gateway_contract::{
    observation_records::{Cursor, TranscriptItemKind},
    session_command_wire::{CommandNotTakenReason, SessionCommandOutcome, SessionCommandResult},
    session_contract::SessionRef,
};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{
    FIXTURE_SESSION_ID, FixtureSessionSource, FixtureUpdate, fixture_session, history_id, record,
};
use crate::session::command_requests::{
    DrivingKind, named_command_id, not_taken, parse_command_id, read_body_range_request,
    read_command_request,
};
use crate::session::session_source::{DrivingCall, SessionSourceError};

/// The answer each command id was given, with its request's digest.
#[derive(Default)]
pub(super) struct FixtureCommands(Mutex<BTreeMap<Uuid, (u64, SessionCommandResult)>>);

/// The session's waiting list and the sessions its forks made.
#[derive(Default)]
pub(super) struct FixtureDrivingState {
    /// Each waiting prompt by its request id: its version and text.
    waiting: Mutex<BTreeMap<String, (u32, String)>>,
    /// Each fork's child session by its session id.
    forks: Mutex<BTreeMap<String, Arc<FixtureSessionSource>>>,
}

/// What one queue change asks of the waiting entry it names.
#[derive(Clone, Copy)]
enum QueueChange {
    SendNow,
    Delete,
    PullBack,
}

impl FixtureSessionSource {
    /// The source holding the session `target` names: this one, or a child a fork made.
    pub(super) fn session_named(
        self: &Arc<Self>,
        target: &SessionRef,
    ) -> Result<Arc<Self>, SessionSourceError> {
        if *target == fixture_session(&self.session_id) {
            return Ok(Arc::clone(self));
        }
        let forks = self
            .driving
            .forks
            .lock()
            .map_err(|_| SessionSourceError::Unavailable)?;
        forks
            .values()
            .find_map(|child| child.session_named(target).ok())
            .ok_or(SessionSourceError::Denied)
    }

    /// Appends one message of `kind` at the next event number and tells every observer.
    pub(super) fn append_message(
        &self,
        kind: TranscriptItemKind,
        text: &str,
    ) -> Result<Cursor, SessionSourceError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| SessionSourceError::Unavailable)?;
        state.cursor.sequence = state
            .cursor
            .sequence
            .checked_add(1)
            .ok_or(SessionSourceError::Unavailable)?;
        let cursor = state.cursor;
        let record = record(
            cursor.sequence,
            &format!("msg_fixture_{}_{}", cursor.epoch, cursor.sequence),
            kind,
            text,
        );
        state.retained.push(record.clone());
        let _ = self.live.send(FixtureUpdate::Item { cursor, record });
        eprintln!(
            "fixture-published epoch={} sequence={}",
            cursor.epoch, cursor.sequence
        );
        Ok(cursor)
    }

    pub(super) fn drive_fixture(
        &self,
        call: DrivingCall,
    ) -> Result<SessionCommandResult, SessionSourceError> {
        if *call.target() != fixture_session(&self.session_id) {
            return Err(SessionSourceError::Denied);
        }
        let mut answered = self
            .commands
            .0
            .lock()
            .map_err(|_| SessionSourceError::Unavailable)?;
        let (read, request) = match call {
            DrivingCall::Status { command_id, .. } => {
                let Some(parsed) = parse_command_id(&command_id) else {
                    return Ok(not_taken(&command_id, CommandNotTakenReason::BadRequest));
                };
                return Ok(answered.get(&parsed).map_or_else(
                    || SessionCommandResult {
                        command_id,
                        outcome: SessionCommandOutcome::UnknownCommand,
                        returned_text: None,
                        router_reply: None,
                    },
                    |(_, result)| result.clone(),
                ));
            }
            DrivingCall::Interrupt { request, .. }
                if read_command_request(&request)
                    .is_ok_and(|read| read.kind != DrivingKind::Interrupt) =>
            {
                // The stop tool takes only a stop, as over the link (R49).
                return Ok(not_taken(
                    named_command_id(&request),
                    CommandNotTakenReason::BadRequest,
                ));
            }
            DrivingCall::Submit { request, .. } | DrivingCall::Interrupt { request, .. } => {
                (read_command_request(&request), request)
            }
            DrivingCall::BodyRange {
                command_id,
                request,
                ..
            } => (read_body_range_request(&command_id, &request), request),
        };
        let Ok(read) = read else {
            return Ok(not_taken(
                named_command_id(&request),
                CommandNotTakenReason::BadRequest,
            ));
        };
        if let Some((fingerprint, result)) = answered.get(&read.command_id) {
            return Ok(if *fingerprint == read.fingerprint {
                result.clone()
            } else {
                not_taken(
                    &result.command_id,
                    CommandNotTakenReason::ConflictingContent,
                )
            });
        }
        let result = self.decide(read.command_id, &read.kind, &request)?;
        answered.insert(read.command_id, (read.fingerprint, result.clone()));
        Ok(result)
    }

    /// Decides one new command: what joins the history, and its answer.
    fn decide(
        &self,
        command_id: Uuid,
        kind: &DrivingKind,
        request: &Map<String, Value>,
    ) -> Result<SessionCommandResult, SessionSourceError> {
        let id = command_id.hyphenated().to_string();
        let action = request.get("action");
        let Some(action_kind) = action
            .and_then(|action| action.get("kind"))
            .and_then(Value::as_str)
        else {
            // A body range read: the fixture keeps no body by reference.
            return Ok(SessionCommandResult {
                command_id: id,
                outcome: SessionCommandOutcome::Read,
                returned_text: None,
                router_reply: Some(json!({ "kind": "ok", "body": { "kind": "notFound" } })),
            });
        };
        let (cursor, ending) = match (kind, action_kind) {
            (DrivingKind::Prompt(prompt), "queuePrompt") => {
                let text = prompt.text.clone().unwrap_or_default();
                let order = self.enqueue(&id, text)?;
                let cursor =
                    self.append_message(TranscriptItemKind::Notice, "fixture queuePrompt")?;
                let ending = json!({
                    "kind": "queued", "eventNumber": cursor.sequence, "order": order, "version": 1,
                });
                (cursor, ending)
            }
            (DrivingKind::Prompt(prompt), _) => {
                let text = prompt.text.as_deref().unwrap_or_default();
                let cursor = self.append_message(TranscriptItemKind::UserMessage, text)?;
                (cursor, received(cursor))
            }
            (_, "sendQueuedNow") => self.change_queue(action, QueueChange::SendNow)?,
            (_, "deleteQueued") => self.change_queue(action, QueueChange::Delete)?,
            (_, "pullBackQueued") => self.change_queue(action, QueueChange::PullBack)?,
            (_, "forkSession") => self.fork()?,
            (DrivingKind::Interrupt | DrivingKind::Other, _) => {
                let cursor = self.append_message(
                    TranscriptItemKind::Notice,
                    &format!("fixture {action_kind}"),
                )?;
                (cursor, received(cursor))
            }
        };
        eprintln!(
            "fixture-command id={id} action={action_kind} receipt={}",
            cursor.sequence
        );
        Ok(SessionCommandResult {
            command_id: id.clone(),
            outcome: SessionCommandOutcome::OnRecord {
                receipt: cursor.sequence,
            },
            returned_text: None,
            router_reply: Some(json!({ "kind": "answered", "requestId": id, "ending": ending })),
        })
    }

    /// Puts a prompt in the waiting list at version 1; answers its place in the list.
    fn enqueue(&self, request_id: &str, text: String) -> Result<usize, SessionSourceError> {
        let mut waiting = self
            .driving
            .waiting
            .lock()
            .map_err(|_| SessionSourceError::Unavailable)?;
        waiting.insert(request_id.to_owned(), (1, text));
        Ok(waiting.len())
    }

    /// One queue change naming its entry and version; a refusal is recorded, as the Router
    /// records one, with the reason and the next move.
    fn change_queue(
        &self,
        action: Option<&Value>,
        change: QueueChange,
    ) -> Result<(Cursor, Value), SessionSourceError> {
        let target = action
            .and_then(|action| action.get("targetRequestId"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let version = action
            .and_then(|action| action.get("expectedVersion"))
            .and_then(Value::as_u64);
        let taken = {
            let mut waiting = self
                .driving
                .waiting
                .lock()
                .map_err(|_| SessionSourceError::Unavailable)?;
            match waiting.get(target) {
                None => Err("unknownEntry"),
                Some((held, _)) if Some(u64::from(*held)) != version => Err("versionMismatch"),
                Some(_) => Ok(waiting
                    .remove(target)
                    .map(|(_, text)| text)
                    .unwrap_or_default()),
            }
        };
        let text = match taken {
            Ok(text) => text,
            Err(reason) => {
                let cursor = self.append_message(
                    TranscriptItemKind::Notice,
                    &format!("fixture refused {reason}"),
                )?;
                let ending = json!({
                    "kind": "refused", "reason": reason, "next": "refreshAndResend",
                    "eventNumber": cursor.sequence,
                });
                return Ok((cursor, ending));
            }
        };
        let (cursor, changed) = match change {
            QueueChange::SendNow => (
                self.append_message(TranscriptItemKind::UserMessage, &text)?,
                json!({ "kind": "released" }),
            ),
            QueueChange::Delete => (
                self.append_message(TranscriptItemKind::Notice, "fixture deleteQueued")?,
                json!({ "kind": "deleted" }),
            ),
            QueueChange::PullBack => (
                self.append_message(TranscriptItemKind::Notice, "fixture pullBackQueued")?,
                json!({ "kind": "pulledBack", "parts": [{ "kind": "text", "text": text }] }),
            ),
        };
        let ending =
            json!({ "kind": "queueChanged", "eventNumber": cursor.sequence, "change": changed });
        Ok((cursor, ending))
    }

    /// Makes a new session holding this one's history so far, under new ids (R57).
    fn fork(&self) -> Result<(Cursor, Value), SessionSourceError> {
        let cursor = self.append_message(TranscriptItemKind::Notice, "fixture forkSession")?;
        let (_, retained) = self.snapshot()?;
        let session_id = format!("{FIXTURE_SESSION_ID}_fork_{}", cursor.sequence);
        let mut child = Self::from_records(cursor.sequence, retained);
        child.session_id.clone_from(&session_id);
        self.driving
            .forks
            .lock()
            .map_err(|_| SessionSourceError::Unavailable)?
            .insert(session_id.clone(), Arc::new(child));
        eprintln!("fixture-forked child={session_id}");
        let ending = json!({
            "kind": "forked",
            "eventNumber": cursor.sequence,
            "child": {
                "sessionId": session_id,
                "centralSessionId": format!("central-{session_id}"),
                "historyId": history_id(cursor.sequence),
            },
        });
        Ok((cursor, ending))
    }
}

/// The Router's ending for a command it saved as received.
fn received(cursor: Cursor) -> Value {
    json!({ "kind": "received", "eventNumber": cursor.sequence })
}

#[cfg(test)]
#[path = "fixture_driving_test.rs"]
mod tests;
