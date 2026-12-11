//! The fixture's driving tools (M4): no Router and no link, so every command is decided at
//! once, as the Router would decide one it admitted. A prompt joins the fixture's history as
//! a user message and a stop, rename, fork or queue change as a notice, each at the next event
//! number, which is the command's receipt; observers see it live. A repeat of a command's id
//! with the same request answers its saved answer, and with another request is not taken
//! (R42); a status question answers the saved answer, or that no such command exists. A body
//! range read finds no body. A child of `fixture_session_source`, so it appends to the
//! fixture's own history.

use std::collections::BTreeMap;
use std::sync::Mutex;

use agentstudio_gateway_contract::{
    observation_records::{Cursor, TranscriptItemKind},
    session_command_wire::{CommandNotTakenReason, SessionCommandOutcome, SessionCommandResult},
};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{FixtureSessionSource, FixtureUpdate, record, require_fixture_target};
use crate::session::command_requests::{
    DrivingKind, named_command_id, not_taken, parse_command_id, read_body_range_request,
    read_command_request,
};
use crate::session::session_source::{DrivingCall, SessionSourceError};

/// The answer each command id was given, with its request's digest.
#[derive(Default)]
pub(super) struct FixtureCommands(Mutex<BTreeMap<Uuid, (u64, SessionCommandResult)>>);

impl FixtureSessionSource {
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
        require_fixture_target(call.target())?;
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
        let action = request
            .get("action")
            .and_then(|action| action.get("kind"))
            .and_then(Value::as_str);
        let Some(action) = action else {
            // A body range read: the fixture keeps no body by reference.
            return Ok(SessionCommandResult {
                command_id: id,
                outcome: SessionCommandOutcome::Read,
                returned_text: None,
                router_reply: Some(json!({ "kind": "ok", "body": { "kind": "notFound" } })),
            });
        };
        let cursor = match kind {
            DrivingKind::Prompt(prompt) => self.append_message(
                TranscriptItemKind::UserMessage,
                prompt.text.as_deref().unwrap_or_default(),
            )?,
            DrivingKind::Interrupt | DrivingKind::Other => {
                self.append_message(TranscriptItemKind::Notice, &format!("fixture {action}"))?
            }
        };
        eprintln!(
            "fixture-command id={id} action={action} receipt={}",
            cursor.sequence
        );
        Ok(SessionCommandResult {
            command_id: id.clone(),
            outcome: SessionCommandOutcome::OnRecord {
                receipt: cursor.sequence,
            },
            returned_text: None,
            router_reply: Some(json!({
                "kind": "answered",
                "requestId": id,
                "ending": { "kind": "received", "eventNumber": cursor.sequence },
            })),
        })
    }
}
