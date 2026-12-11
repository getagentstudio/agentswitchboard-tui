//! Driving a session over the link (M4, gw/DEL-05): the link source's side of the driving
//! tools. The source holds the one command owner (`link_command_owner`) once it is given the
//! process's clock; each call hands its command to the owner and answers once the command
//! ended, once its prompt's text came back (R44), or at the call bound (A17), whichever is
//! first, with where the command stands then. The command itself carries on.

use std::sync::Arc;

use agentstudio_gateway_contract::session_command_wire::{
    CommandNotTakenReason, SessionCommandResult,
};
use agentstudio_link_quiche::LinkClock;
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

/// What a waiting call answers on.
#[derive(Clone, Copy)]
enum AnswerWhen {
    /// The command ended or its text came back.
    Submitted,
    /// The status question is no longer on the link.
    Asked,
}

impl LinkSessionSource {
    /// The same source, driving sessions too: its commands are ticked on `clock`, and
    /// `connection` is the connection admitting reads now, if one does. Call inside a Tokio
    /// runtime.
    #[must_use]
    pub fn with_command_driving(
        self,
        clock: Arc<dyn LinkClock>,
        connection: Option<ConnectionNumber>,
    ) -> Self {
        let owner = LinkCommandOwner::start(self.commands.clone(), clock, connection);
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
        let (command_id, waiting, when) = match call {
            DrivingCall::Submit { request, .. } | DrivingCall::Interrupt { request, .. }
                if read_command_request(&request).is_err() =>
            {
                return Ok(not_taken(
                    named_command_id(&request),
                    CommandNotTakenReason::BadRequest,
                ));
            }
            DrivingCall::Interrupt { request, .. }
                if read_command_request(&request)
                    .is_ok_and(|read| read.kind != DrivingKind::Interrupt) =>
            {
                // The stop tool takes only a stop: anything else would jump the line (R49).
                return Ok(not_taken(
                    named_command_id(&request),
                    CommandNotTakenReason::BadRequest,
                ));
            }
            DrivingCall::Submit { request, .. } | DrivingCall::Interrupt { request, .. } => {
                let Ok(read) = read_command_request(&request) else {
                    return Ok(not_taken(
                        named_command_id(&request),
                        CommandNotTakenReason::BadRequest,
                    ));
                };
                let command_id = read.command_id;
                let waiting = owner.submit(session, read, &request, DrivingTool::Command);
                (command_id, waiting, AnswerWhen::Submitted)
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
                (command_id, waiting, AnswerWhen::Submitted)
            }
            DrivingCall::Status { command_id, .. } => {
                let Some(parsed) = parse_command_id(&command_id) else {
                    return Ok(not_taken(&command_id, CommandNotTakenReason::BadRequest));
                };
                match owner.ask_status(parsed) {
                    Ok(waiting) => (parsed, waiting, AnswerWhen::Asked),
                    Err(_) => return Ok(CommandView::unknown_command().result(parsed)),
                }
            }
        };
        Ok(answer_within_bound(owner, command_id, waiting, when).await)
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
    let mut bound = clock.sleep_until(clock.now().after(COMMAND_CALL_LIMIT));
    loop {
        {
            let view = waiting.borrow_and_update();
            let answers = match when {
                AnswerWhen::Submitted => view.answers_a_submit(),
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
