//! Short-lived settings and upload calls share the link's request sequence.
//! A waiter owns one outstanding call, never a copy of the upload.
use super::{
    ConnectionNumber, GatewayCommand, GatewayOutput, LinkCommandOwner, LinkSessionRef, RequestId,
};
use crate::session::session_source::SessionSourceError::{self, Unavailable};
use agentstudio_link_wire::wire_limits::COMMAND_CALL_LIMIT;
use agentstudio_link_wire::{
    CommandArguments, CommandCall, CommandCallKind, CommandPiece, CommandWireOutcome,
    StagePieceBytes,
};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

pub(super) type Pending =
    std::collections::BTreeMap<RequestId, oneshot::Sender<CommandWireOutcome>>;
pub(crate) enum DirectCall {
    Call(CommandCallKind, CommandArguments),
    Piece {
        stage_id: String,
        stage_seq: u32,
        payload: StagePieceBytes,
    },
}
struct Lease<'a> {
    owner: &'a LinkCommandOwner,
    request: RequestId,
    connection: ConnectionNumber,
}
impl Drop for Lease<'_> {
    fn drop(&mut self) {
        let abandoned = self.owner.lock().pending.remove(&self.request).is_some();
        if abandoned {
            (self.owner.send)(GatewayCommand::RetireCommandCall {
                connection: self.connection,
                request: self.request,
            });
            self.owner.tick_now();
        }
    }
}
impl LinkCommandOwner {
    pub(crate) async fn direct(
        &self,
        session: LinkSessionRef,
        call: DirectCall,
        cancel: &CancellationToken,
    ) -> Result<Vec<u8>, SessionSourceError> {
        let (send, answer) = oneshot::channel();
        let (request, connection) = {
            let mut state = self.lock();
            let connection = state.connection.ok_or(Unavailable)?;
            if state.pending.len() + state.calls.len()
                >= super::UPWARD_STREAM_SLOTS.saturating_sub(1)
                || cancel.is_cancelled()
            {
                return Err(Unavailable);
            }
            let request = state.machine.reserve_call_id();
            state.pending.insert(request, send);
            (request, connection)
        };
        let _lease = Lease {
            owner: self,
            request,
            connection,
        };
        let message = match call {
            DirectCall::Call(kind, arguments) => GatewayCommand::SendCommandCall {
                connection,
                call: CommandCall {
                    request_id: request,
                    session,
                    kind,
                    arguments,
                },
            },
            DirectCall::Piece {
                stage_id,
                stage_seq,
                payload,
            } => GatewayCommand::SendCommandPiece {
                connection,
                piece: CommandPiece {
                    request_id: request,
                    session,
                    stage_id,
                    stage_seq,
                    payload,
                },
            },
        };
        (self.send)(message);
        tokio::select! {
            result = answer => match result {
                Ok(CommandWireOutcome::Answered(reply)) => Ok(reply.as_bytes().to_vec()),
                Ok(CommandWireOutcome::Refused(_)) => Err(SessionSourceError::Denied),
                _ => Err(Unavailable),
            },
            () = cancel.cancelled() => Err(Unavailable),
            () = self.clock.sleep_until(self.clock.now().after(COMMAND_CALL_LIMIT)) => Err(Unavailable),
        }
    }
}
pub(super) fn deliver(state: &mut super::OwnerState, output: &GatewayOutput) {
    match output {
        GatewayOutput::CommandReply { connection, reply }
            if state.connection == Some(*connection) =>
        {
            if let Some(answer) = state.pending.remove(&reply.request_id) {
                let _ = answer.send(reply.outcome.clone());
            }
        }
        GatewayOutput::CommandStreamFailed {
            connection,
            request,
            ..
        } if state.connection == Some(*connection) => {
            state.pending.remove(request);
        }
        GatewayOutput::ConnectionLost { connection } if state.connection == Some(*connection) => {
            state.pending.clear()
        }
        _ => {}
    }
}
