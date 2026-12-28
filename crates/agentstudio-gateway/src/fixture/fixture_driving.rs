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

use super::{FixtureSessionSource, FixtureUpdate, fixture_session, history_id, record};
use crate::session::command_requests::{
    DrivingKind, named_command_id, not_taken, parse_command_id, read_body_range_request,
    read_command_request,
};
use crate::session::session_source::{DrivingCall, SessionSourceError};

/// The answer each command id was given, with its request's digest.
#[derive(Default)]
pub(super) struct FixtureCommands(Mutex<BTreeMap<Uuid, (u64, SessionCommandResult)>>);

struct QueuedPrompt {
    version: u32,
    display: String,
    parts: Vec<Value>,
}

/// Waiting prompts and the child sessions this fixture serves.
#[derive(Default)]
pub(super) struct FixtureDrivingState {
    #[cfg(any(test, feature = "fixture-gateway"))]
    chat_hold: scripted_chat::ChatHold,
    #[cfg(any(test, feature = "fixture-gateway"))]
    archived: std::sync::atomic::AtomicBool,
    #[cfg(any(test, feature = "fixture-gateway"))]
    side_chat: Mutex<Option<FixtureSideChat>>,
    daily: Mutex<Option<DailySession>>,
    attachments: Mutex<BTreeMap<String, Value>>,
    waiting: Mutex<BTreeMap<String, QueuedPrompt>>,
    children: Mutex<BTreeMap<String, Arc<FixtureSessionSource>>>,
}

#[cfg(any(test, feature = "fixture-gateway"))]
#[path = "scripted_chat.rs"]
mod scripted_chat;
#[cfg(any(test, feature = "fixture-gateway"))]
struct FixtureSideChat {
    id: String,
    turns: u64,
}

#[path = "daily_session.rs"]
mod daily_session;
use daily_session::DailySession;

/// What one queue change asks of the waiting entry it names.
#[derive(Clone, Copy)]
enum QueueChange {
    SendNow,
    Delete,
    PullBack,
}

pub(in crate::fixture) enum SelectedSession<'a> {
    Root(&'a FixtureSessionSource),
    Child(Arc<FixtureSessionSource>),
}
impl std::ops::Deref for SelectedSession<'_> {
    type Target = FixtureSessionSource;
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Root(root) => root,
            Self::Child(child) => child,
        }
    }
}
impl FixtureSessionSource {
    #[cfg(any(test, feature = "fixture-gateway"))]
    pub(in crate::fixture) fn archived(&self) -> bool {
        self.driving
            .archived
            .load(std::sync::atomic::Ordering::Acquire)
    }

    pub(in crate::fixture) fn fork_ids(&self) -> Vec<String> {
        self.driving
            .children
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keys()
            .cloned()
            .collect()
    }

    #[cfg(any(test, feature = "fixture-gateway"))]
    pub(super) async fn wait_for_script(
        &self,
        call: &DrivingCall,
    ) -> Result<(), SessionSourceError> {
        self.driving.chat_hold.wait_for_script(call).await
    }
    #[cfg(any(test, feature = "fixture-gateway"))]
    pub(super) fn release_side_chat(&self) -> bool {
        self.driving.chat_hold.advance()
    }

    #[cfg(any(test, feature = "fixture-gateway"))]
    fn side_chat_action(
        &self,
        id: &str,
        action: &Value,
        close: bool,
    ) -> Result<(Cursor, Value), SessionSourceError> {
        let mut chat = self
            .driving
            .side_chat
            .lock()
            .map_err(|_| SessionSourceError::Unavailable)?;
        let supplied = action.get("sideChatId");
        if let Some(thread) = supplied {
            if !chat
                .as_ref()
                .is_some_and(|current| thread.as_str() == Some(&current.id))
            {
                return self.refuse_fixture("sideChatUnsupported");
            }
        } else if close {
            return self.refuse_fixture("sideChatUnsupported");
        }
        let receipt = || {
            self.append_event(
                1,
                agentstudio_gateway_contract::observation_records::TranscriptEvent::ReceiptStep,
            )
        };
        if close {
            let cursor = receipt()?;
            *chat = None;
            return Ok((
                cursor,
                json!({"kind":"sideChatClosed","eventNumber":cursor.sequence}),
            ));
        }
        let Some(question) = action
            .get("question")
            .and_then(Value::as_str)
            .filter(|q| agentstudio_gateway_contract::session_command_wire::valid_side_question(q))
        else {
            return self.refuse_fixture("sideChatUnsupported");
        };
        let mut next = FixtureSideChat {
            id: format!("side-{id}"),
            turns: 1,
        };
        if supplied.is_some()
            && let Some(current) = chat.as_ref()
        {
            next.id.clone_from(&current.id);
            next.turns = current
                .turns
                .checked_add(1)
                .ok_or(SessionSourceError::Unavailable)?;
        }
        let cursor = receipt()?;
        let ending = json!({"kind":"sideChatAnswered","eventNumber":cursor.sequence,"sideChatId":next.id,
            "answerMarkdown":format!("**Fixture answer {}**\n\n{}",next.turns,question)});
        *chat = Some(next);
        Ok((cursor, ending))
    }

    /// The source holding the session `target` names: this one, or a child created or forked here.
    pub(in crate::fixture) fn session_named(
        &self,
        target: &SessionRef,
    ) -> Result<SelectedSession<'_>, SessionSourceError> {
        if *target == fixture_session(&self.session_id) {
            return Ok(SelectedSession::Root(self));
        }
        let children = self
            .driving
            .children
            .lock()
            .map_err(|_| SessionSourceError::Unavailable)?;
        children
            .values()
            .find_map(|child| match child.session_named(target).ok()? {
                SelectedSession::Root(_) => Some(SelectedSession::Child(Arc::clone(child))),
                SelectedSession::Child(found) => Some(SelectedSession::Child(found)),
            })
            .ok_or(SessionSourceError::Denied)
    }

    #[cfg(any(test, feature = "fixture-gateway"))]
    pub(in crate::fixture) fn register_child(
        &self,
        id: &str,
        clock: Arc<dyn agentstudio_link_core::LinkClock>,
        assistant: Option<&str>,
    ) -> Result<(), SessionSourceError> {
        let mut sessions = self
            .driving
            .children
            .lock()
            .map_err(|_| SessionSourceError::Unavailable)?;
        if sessions.contains_key(id) {
            return Err(SessionSourceError::Denied);
        }
        let mut child =
            Self::from_records(1, Vec::new()).with_timing(super::ReadTiming::default(), clock);
        child.session_id = id.to_owned();
        if id.starts_with("ses_daily_") {
            child.enable_daily_driving();
        }
        if let Some(message) = assistant {
            child.append_message(TranscriptItemKind::AgentMessage, message)?;
        }
        sessions.insert(id.to_owned(), Arc::new(child));
        Ok(())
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
        // Approval and turn signals advance the receipt but take no
        // transcript place. Keep the next place for the scripted reply.
        let order = if kind == TranscriptItemKind::UserMessage {
            super::items_as_of(&state.retained, cursor.sequence)
                .last()
                .map_or(0, |saved| saved.view.order)
                .checked_add(1)
                .ok_or(SessionSourceError::Unavailable)?
        } else {
            cursor.sequence
        };
        let mut record = record(
            order,
            &format!("msg_fixture_{}_{}", cursor.epoch, cursor.sequence),
            kind,
            text,
        );
        if order != cursor.sequence {
            let saved = super::items_as_of(std::slice::from_ref(&record), order)
                .pop()
                .ok_or(SessionSourceError::Unavailable)?;
            record.event =
                agentstudio_gateway_contract::observation_records::TranscriptEvent::SessionItem {
                    item: saved.item,
                };
            record.sequence = cursor.sequence;
        }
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
                let order = self.enqueue(
                    &id,
                    QueuedPrompt {
                        version: 1,
                        display: self.display_prompt(prompt, action)?,
                        parts: self.prompt_parts(prompt)?,
                    },
                )?;
                let cursor = self.publish_queue()?;
                let ending = json!({
                    "kind": "queued", "eventNumber": cursor.sequence, "order": order, "version": 1,
                });
                (cursor, ending)
            }
            (DrivingKind::Prompt(prompt), _) => {
                let text = self.display_prompt(prompt, action)?;
                let cursor = self.append_message(TranscriptItemKind::UserMessage, &text)?;
                self.start_daily_turn(&id)?;
                (cursor, received(cursor))
            }
            (_, "renameSession") => self.rename_fixture(action)?,
            #[cfg(any(test, feature = "fixture-gateway"))]
            (_, "compactSession") if self.daily_turn_running()? => {
                self.refuse_fixture("turnRunning")?
            }
            #[cfg(any(test, feature = "fixture-gateway"))]
            (_, "compactSession") => {
                let cursor =
                    self.append_message(TranscriptItemKind::Notice, "Session compacted")?;
                (
                    cursor,
                    json!({"kind":"compactionStarted","turnId":id,"eventNumber":cursor.sequence}),
                )
            }
            #[cfg(any(test, feature = "fixture-gateway"))]
            (_, "closeSession" | "archiveSession") => {
                let mut daily = self
                    .driving
                    .daily
                    .lock()
                    .map_err(|_| SessionSourceError::Unavailable)?;
                if let Some(session) = daily.as_mut() {
                    session.end_turn(self)?;
                }
                let cursor = self.append_event(
                    1,
                    agentstudio_gateway_contract::observation_records::TranscriptEvent::ReceiptStep,
                )?;
                let ending = if action_kind == "archiveSession" {
                    self.driving
                        .archived
                        .store(true, std::sync::atomic::Ordering::Release);
                    "archived"
                } else {
                    "closed"
                };
                (cursor, json!({"kind":ending,"eventNumber":cursor.sequence}))
            }
            #[cfg(any(test, feature = "fixture-gateway"))]
            (_, "sideChat" | "closeSideChat") => self.side_chat_action(
                &id,
                action.ok_or(SessionSourceError::Denied)?,
                action_kind == "closeSideChat",
            )?,
            (_, "resumeQueue") => self.resume_fixture()?,
            (_, "rewindSession") => self.refuse_fixture("rewindUnsupported")?,
            (_, "forkSession")
                if self.daily_enabled()?
                    || action.is_some_and(|a| a.get("cutItemId").is_some()) =>
            {
                self.refuse_fixture("forkUnsupported")?
            }
            (DrivingKind::Interrupt, _) if self.daily_enabled()? => self.stop_daily_turn(action)?,
            (_, "slashCommand") => {
                let name = action
                    .and_then(|v| v.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let cursor =
                    self.append_message(TranscriptItemKind::Notice, &format!("fixture /{name}"))?;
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
    fn enqueue(&self, request_id: &str, prompt: QueuedPrompt) -> Result<usize, SessionSourceError> {
        let mut waiting = self
            .driving
            .waiting
            .lock()
            .map_err(|_| SessionSourceError::Unavailable)?;
        waiting.insert(request_id.to_owned(), prompt);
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
                Some(held) if Some(u64::from(held.version)) != version => Err("versionMismatch"),
                Some(_) => waiting.remove(target).ok_or("unknownEntry"),
            }
        };
        let prompt = match taken {
            Ok(prompt) => prompt,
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
                self.append_message(TranscriptItemKind::UserMessage, &prompt.display)?,
                json!({ "kind": "released" }),
            ),
            QueueChange::Delete => (
                self.append_message(TranscriptItemKind::Notice, "fixture deleteQueued")?,
                json!({ "kind": "deleted" }),
            ),
            QueueChange::PullBack => (
                self.append_message(TranscriptItemKind::Notice, "fixture pullBackQueued")?,
                json!({ "kind": "pulledBack", "parts": prompt.parts }),
            ),
        };
        self.publish_queue()?;
        let ending =
            json!({ "kind": "queueChanged", "eventNumber": cursor.sequence, "change": changed });
        Ok((cursor, ending))
    }

    /// Makes a new session holding this one's history so far, under new ids (R57).
    fn fork(&self) -> Result<(Cursor, Value), SessionSourceError> {
        let cursor = self.append_message(TranscriptItemKind::Notice, "fixture forkSession")?;
        let (_, retained) = self.snapshot()?;
        let session_id = format!("{}_fork_{}", self.session_id, cursor.sequence);
        let mut child = Self::from_records(cursor.sequence, retained);
        child.session_id.clone_from(&session_id);
        child.holds = self.holds.clone();
        self.driving
            .children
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

#[path = "fixture_attachments.rs"]
mod fixture_attachments;

/// The Router's ending for a command it saved as received.
fn received(cursor: Cursor) -> Value {
    json!({ "kind": "received", "eventNumber": cursor.sequence })
}

#[cfg(test)]
#[path = "fixture_driving_test.rs"]
mod tests;
