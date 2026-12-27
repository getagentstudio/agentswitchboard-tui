//! Driving a session over the link (M4, gw/DEL-05): the link source's side of the driving
//! tools. The source holds the one command owner (`link_command_owner`) once it is given the
//! process's clock; each call hands its command to the owner and answers once the command
//! ended, once its prompt's text came back (R44), or at the call bound (A17), whichever is
//! first, with where the command stands then. The command itself carries on.

use std::sync::Arc;

use agentstudio_gateway_contract::session_command_wire::{
    CommandNotTakenReason, SessionCommandResult,
};
use agentstudio_link_core::LinkClock;
use agentstudio_link_wire::ConnectionNumber;
use agentstudio_link_wire::wire_limits::COMMAND_CALL_LIMIT;
use tokio::sync::watch;
use uuid::Uuid;

use super::link_command_owner::LinkCommandOwner;
use super::link_command_views::{CommandView, DrivingTool};
use super::link_session_source::LinkSessionSource;
use crate::session::command_requests::{
    DrivingKind, named_command_id, not_taken, parse_command_id, read_body_range_request,
    read_command_request,
};
use crate::session::session_source::{DrivingCall, SessionSourceError};

#[cfg(test)]
#[path = "link_session_driving_test.rs"]
mod tests;

/// What a waiting call answers on.
#[derive(Clone, Copy)]
enum AnswerWhen {
    /// The command ended or its text came back.
    Submitted(std::time::Duration),
    /// The status question is no longer on the link.
    Asked,
}

impl<S: crate::ports::task_spawner::TaskSpawner> LinkSessionSource<S> {
    /// The same source, driving sessions too: its commands are ticked on `clock`, and
    /// `connection` is the connection admitting reads now, if one does. Its ticker runs through the injected spawner.
    #[must_use]
    pub fn with_command_driving(
        self,
        clock: Arc<dyn LinkClock>,
        connection: Option<ConnectionNumber>,
    ) -> Self {
        let owner = LinkCommandOwner::new(self.commands.clone(), clock, connection)
            .with_structured_staging(self.version.0 == 2)
            .start(&self.spawner);
        // Set once: a source given a second clock keeps its first owner.
        let _ = self.driving.set(owner);
        self
    }

    pub(super) async fn drive_on_link(
        &self,
        call: DrivingCall,
    ) -> Result<SessionCommandResult, SessionSourceError> {
        let owner = self.driving.get().ok_or(SessionSourceError::Unavailable)?;
        let session = self
            .addresses
            .link_session(call.target())
            .ok_or(SessionSourceError::Denied)?;
        let interrupt = matches!(&call, DrivingCall::Interrupt { .. });
        let (command_id, waiting, when) = match call {
            DrivingCall::Submit { request, .. } | DrivingCall::Interrupt { request, .. } => {
                let Ok(read) = read_command_request(&request) else {
                    return Ok(not_taken(
                        named_command_id(&request),
                        CommandNotTakenReason::BadRequest,
                    ));
                };
                if self.version.0 == 1
                    && (request
                        .get("action")
                        .and_then(|a| a.get("kind"))
                        .and_then(serde_json::Value::as_str)
                        == Some("compactSession")
                        || matches!(&read.kind,DrivingKind::Prompt(prompt) if !prompt.attachments.is_empty()))
                {
                    return Ok(not_taken(
                        named_command_id(&request),
                        CommandNotTakenReason::OlderRouter,
                    ));
                }
                // Only a stop can jump the line (R49).
                if interrupt && read.kind != DrivingKind::Interrupt {
                    return Ok(not_taken(
                        named_command_id(&request),
                        CommandNotTakenReason::BadRequest,
                    ));
                }
                let command_id = read.command_id;
                let waiting = owner.submit(session, read, &request, DrivingTool::Command);
                let limit =
                    if agentstudio_gateway_contract::session_command_wire::is_long_session_command(
                        &request,
                    ) {
                        agentstudio_link_wire::wire_limits::LONG_COMMAND_GATEWAY_BUDGET
                    } else {
                        COMMAND_CALL_LIMIT
                    };
                (command_id, waiting, AnswerWhen::Submitted(limit))
            }
            DrivingCall::BodyRange {
                command_id,
                request,
                ..
            } => {
                let Ok(read) = read_body_range_request(&command_id, &request) else {
                    return Ok(not_taken(&command_id, CommandNotTakenReason::BadRequest));
                };
                let command_id = read.command_id;
                let waiting = owner.submit(session, read, &request, DrivingTool::BodyRange);
                (
                    command_id,
                    waiting,
                    AnswerWhen::Submitted(COMMAND_CALL_LIMIT),
                )
            }
            DrivingCall::Status { command_id, .. } => {
                let Some(parsed) = parse_command_id(&command_id) else {
                    return Ok(not_taken(&command_id, CommandNotTakenReason::BadRequest));
                };
                let waiting = owner.ask_status(session, parsed);
                (parsed, waiting, AnswerWhen::Asked)
            }
        };
        let reply = answer_within_bound(owner, command_id, waiting, when).await;
        if reply
            .router_reply
            .as_ref()
            .and_then(|r| r.get("kind"))
            .and_then(serde_json::Value::as_str)
            == Some("olderRouter")
        {
            return Ok(not_taken(
                &reply.command_id,
                CommandNotTakenReason::OlderRouter,
            ));
        }
        Ok(reply)
    }
}

/// Waits on the command's view until it answers `when`, or until the call bound (A17).
async fn answer_within_bound(
    owner: &LinkCommandOwner,
    command_id: Uuid,
    mut waiting: watch::Receiver<CommandView>,
    when: AnswerWhen,
) -> SessionCommandResult {
    let clock = owner.clock();
    let limit = match when {
        AnswerWhen::Submitted(limit) => limit,
        AnswerWhen::Asked => COMMAND_CALL_LIMIT,
    };
    let mut bound = clock.sleep_until(clock.now().after(limit));
    loop {
        {
            let view = waiting.borrow_and_update();
            let answers = match when {
                AnswerWhen::Submitted(_) => view.answers_a_submit(),
                AnswerWhen::Asked => view.answers_a_status(),
            };
            if answers {
                return view.result(command_id);
            }
        }
        tokio::select! {
            changed = waiting.changed() => {
                if changed.is_err() {
                    break;
                }
            }
            () = &mut bound => {
                // The machine's own bound has passed with this one: it gives a prompt's text
                // back now, not at its next tick.
                owner.tick_now();
                break;
            }
        }
    }
    waiting.borrow().result(command_id)
}
