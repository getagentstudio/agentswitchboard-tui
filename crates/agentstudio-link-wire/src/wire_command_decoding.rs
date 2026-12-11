//! Reading the upward command messages (M4, R49, R50): a command call with
//! its Router arguments, a staged prompt's piece and a call's reply. Each
//! bound is checked here, at the frame boundary, and a kind or reason the
//! wire does not name is refused, never guessed. A child of
//! `wire_frame_decoder`.

use super::FramingError;
use super::wire_envelope_reader::EnvelopeReader;
use crate::command_messages::{
    CommandArguments, CommandWireOutcome, MAX_STAGE_ID_BYTES, StagePieceBytes,
    command_call_kind_from_code, command_refusal_from_code,
};
use crate::read_endings::RouterReply;
use crate::wire_frame_encoder::{TAG_COMMAND_CALL, TAG_COMMAND_PIECE};
use crate::wire_limits::{COMMAND_INLINE_MAX_BYTES, STAGE_PIECE_MAX_BYTES};
use crate::wire_messages::{CommandCall, CommandPiece, CommandReply, LinkMessage, RequestId};

/// Decodes the command message `tag` names; the caller routes only the
/// three command tags here.
pub(super) fn decode_command_message(
    tag: u8,
    envelope: &mut EnvelopeReader<'_>,
    payload: &[u8],
) -> Result<LinkMessage, FramingError> {
    let request_id = RequestId(envelope.u64()?);
    Ok(match tag {
        TAG_COMMAND_CALL => {
            let session = envelope.session()?;
            let kind = command_call_kind_from_code(envelope.u8()?)
                .ok_or(FramingError::MalformedEnvelope("unknown command kind"))?;
            if payload.len() > COMMAND_INLINE_MAX_BYTES {
                return Err(FramingError::OversizedCommand { len: payload.len() });
            }
            let arguments = CommandArguments::new(payload.to_vec()).ok_or(
                FramingError::MalformedEnvelope("a command call with no arguments"),
            )?;
            LinkMessage::CommandCall(CommandCall {
                request_id,
                session,
                kind,
                arguments,
            })
        }
        TAG_COMMAND_PIECE => {
            let session = envelope.session()?;
            let stage_id = envelope.text(MAX_STAGE_ID_BYTES)?;
            let stage_seq = envelope.u32()?;
            if payload.len() > STAGE_PIECE_MAX_BYTES {
                return Err(FramingError::OversizedStagePiece { len: payload.len() });
            }
            let payload = StagePieceBytes::new(payload.to_vec())
                .ok_or(FramingError::MalformedEnvelope("an empty stage piece"))?;
            LinkMessage::CommandPiece(CommandPiece {
                request_id,
                session,
                stage_id,
                stage_seq,
                payload,
            })
        }
        _ => {
            let outcome = match envelope.u8()? {
                1 => CommandWireOutcome::Answered(RouterReply::new(payload.to_vec()).ok_or(
                    FramingError::MalformedEnvelope("an answered command with no reply"),
                )?),
                2 => CommandWireOutcome::Refused(
                    command_refusal_from_code(envelope.u8()?)
                        .ok_or(FramingError::MalformedEnvelope("unknown command refusal"))?,
                ),
                3 => CommandWireOutcome::Unavailable,
                _ => return Err(FramingError::MalformedEnvelope("unknown command outcome")),
            };
            if !matches!(outcome, CommandWireOutcome::Answered(_)) && !payload.is_empty() {
                return Err(FramingError::MalformedEnvelope(
                    "router bytes on a command reply without an answer",
                ));
            }
            LinkMessage::CommandReply(CommandReply {
                request_id,
                outcome,
            })
        }
    })
}
