//! Framing on the link, writing side: a 4-byte big-endian length, then one
//! link body.
//!
//! A body is one envelope (at most 4 KiB, including its own 2-byte length)
//! followed by at most one Router frame (at most 512 KiB), so a body is at
//! most 516 KiB. The message tags written here are the ones
//! `wire_frame_decoder` reads. A command call carries its Router arguments,
//! and a piece its body bytes, after the envelope like a Router frame.

use crate::command_messages::{
    CommandWireOutcome, MAX_STAGE_ID_BYTES, command_call_kind_code, command_refusal_code,
};
use crate::read_endings::{
    ControlRefusal, FollowEnd, PageEnd, PageFailureReason, PageRefusalReason, StreamRefusal,
    TicketRefusalReason,
};
use crate::wire_limits::{LENGTH_PREFIX_BYTES, MAX_ENVELOPE_BYTES};
use crate::wire_messages::{
    ApplicationTag, FollowStart, LinkFrame, LinkMessage, MAX_SEARCH_TEXT_BYTES,
    MAX_SESSION_ID_BYTES, PageQuery, PageRange, RouterReadTool, ScreenFocus, SessionRef,
    StreamKind,
};

/// Why a frame could not be encoded.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EncodeError {
    #[error("envelope of {len} bytes exceeds the 4 KiB limit")]
    OversizedEnvelope { len: usize },
    #[error("field too long: {0}")]
    FieldTooLong(&'static str),
}

pub(crate) const TAG_STREAM_OPEN: u8 = 1;
pub(crate) const TAG_HELLO: u8 = 2;
pub(crate) const TAG_HELLO_ACCEPTED: u8 = 3;
pub(crate) const TAG_CONTROL_REFUSED: u8 = 4;
pub(crate) const TAG_SWITCH: u8 = 5;
pub(crate) const TAG_STREAM_REFUSED: u8 = 6;
pub(crate) const TAG_PAGE_REQUEST: u8 = 7;
pub(crate) const TAG_PAGE_ITEM: u8 = 8;
pub(crate) const TAG_PAGE_END: u8 = 9;
pub(crate) const TAG_FOLLOW_REQUEST: u8 = 10;
pub(crate) const TAG_FOLLOW_EVENT: u8 = 11;
pub(crate) const TAG_FOLLOW_END: u8 = 12;
pub(crate) const TAG_PRESENT_WORKSPACE_TICKET: u8 = 13;
pub(crate) const TAG_WORKSPACE_TICKET_ACCEPTED: u8 = 14;
pub(crate) const TAG_WORKSPACE_TICKET_REFUSED: u8 = 15;
pub(crate) const TAG_FOLLOW_PIECE: u8 = 16;
pub(crate) const TAG_COMMAND_CALL: u8 = 17;
pub(crate) const TAG_COMMAND_PIECE: u8 = 18;
pub(crate) const TAG_COMMAND_REPLY: u8 = 19;
pub(crate) const TAG_START_OPTIONS: u8 = 20;

/// The wire code of each Router read tool; `wire_frame_decoder` reads it back.
pub(crate) fn router_tool_code(tool: RouterReadTool) -> u8 {
    match tool {
        RouterReadTool::Page => 1,
        RouterReadTool::Search => 2,
        RouterReadTool::Inspect => 3,
        RouterReadTool::WaitingApprovals => 4,
        RouterReadTool::Capabilities => 5,
        RouterReadTool::StartOptions => 6,
        RouterReadTool::FilesFind => 7,
        RouterReadTool::AccountOptions => 8,
    }
}

/// The Router read tool a wire code names.
pub(crate) fn router_tool_from_code(code: u8) -> Option<RouterReadTool> {
    [
        RouterReadTool::Page,
        RouterReadTool::Search,
        RouterReadTool::Inspect,
        RouterReadTool::WaitingApprovals,
        RouterReadTool::Capabilities,
        RouterReadTool::StartOptions,
        RouterReadTool::FilesFind,
        RouterReadTool::AccountOptions,
    ]
    .into_iter()
    .find(|tool| router_tool_code(*tool) == code)
}

/// The follow ending a wire code names.
pub(crate) fn follow_end_from_code(code: u8) -> Option<FollowEnd> {
    [
        FollowEnd::Continue,
        FollowEnd::StartAgain,
        FollowEnd::Stop,
        FollowEnd::NotAdmitted,
    ]
    .into_iter()
    .find(|end| follow_end_code(*end) == code)
}

/// The wire code of each follow ending; `wire_frame_decoder` reads it back.
pub(crate) fn follow_end_code(end: FollowEnd) -> u8 {
    match end {
        FollowEnd::Continue => 1,
        FollowEnd::StartAgain => 2,
        FollowEnd::Stop => 3,
        FollowEnd::NotAdmitted => 4,
    }
}

pub(crate) const ENVELOPE_LENGTH_BYTES: usize = 2;

/// The wire code of each ticket refusal; `wire_frame_decoder` reads it back.
pub(crate) fn ticket_refusal_code(reason: TicketRefusalReason) -> u8 {
    match reason {
        TicketRefusalReason::Malformed => 1,
        TicketRefusalReason::InvalidSignature => 2,
        TicketRefusalReason::Expired => 3,
        TicketRefusalReason::RevokedOrStaleFence => 4,
        TicketRefusalReason::WrongTarget => 5,
        TicketRefusalReason::IdentityNotCurrent => 6,
        TicketRefusalReason::RefreshIdentityMismatch => 7,
        TicketRefusalReason::AuthorityUnavailable => 8,
    }
}

/// Encodes one frame as its length prefix plus body.
pub fn encode_link_frame(frame: &LinkFrame) -> Result<Vec<u8>, EncodeError> {
    let mut envelope = EnvelopeWriter::default();
    envelope.put_u16(frame.version.0);
    envelope.put_u64(frame.connection.0);
    let payload = encode_message(&mut envelope, &frame.message)?;
    let envelope_len = ENVELOPE_LENGTH_BYTES + envelope.bytes.len();
    if envelope_len > MAX_ENVELOPE_BYTES {
        return Err(EncodeError::OversizedEnvelope { len: envelope_len });
    }
    let payload_len = payload.map_or(0, <[u8]>::len);
    let body_len = envelope_len + payload_len;
    let mut encoded = Vec::with_capacity(LENGTH_PREFIX_BYTES + body_len);
    // Both lengths are bounded above (516 KiB and 4 KiB), so they fit.
    encoded.extend_from_slice(&u32::try_from(body_len).unwrap_or(u32::MAX).to_be_bytes());
    encoded.extend_from_slice(
        &u16::try_from(envelope_len)
            .unwrap_or(u16::MAX)
            .to_be_bytes(),
    );
    encoded.extend_from_slice(&envelope.bytes);
    if let Some(payload) = payload {
        encoded.extend_from_slice(payload);
    }
    Ok(encoded)
}

/// Writes the message's envelope fields and returns the payload that follows
/// the envelope: a Router frame or a workspace ticket, never both.
fn encode_message<'message>(
    envelope: &mut EnvelopeWriter,
    message: &'message LinkMessage,
) -> Result<Option<&'message [u8]>, EncodeError> {
    match message {
        LinkMessage::StreamOpen(header) => {
            envelope.put_u8(TAG_STREAM_OPEN);
            envelope.put_u8(match header.application {
                ApplicationTag::Sessions => 1,
            });
            envelope.put_u8(match header.kind {
                StreamKind::Control => 1,
                StreamKind::LiveFollow => 2,
                StreamKind::Page => 3,
                StreamKind::Command => 4,
            });
        }
        LinkMessage::Hello => envelope.put_u8(TAG_HELLO),
        LinkMessage::HelloAccepted => envelope.put_u8(TAG_HELLO_ACCEPTED),
        LinkMessage::ControlRefused(ControlRefusal::UnsupportedVersion { offered, served }) => {
            envelope.put_u8(TAG_CONTROL_REFUSED);
            envelope.put_u8(1);
            envelope.put_u16(*offered);
            envelope.put_u16(*served);
        }
        LinkMessage::Switch(focus) => {
            envelope.put_u8(TAG_SWITCH);
            envelope.put_focus(focus)?;
        }
        LinkMessage::StreamRefused(refusal) => {
            envelope.put_u8(TAG_STREAM_REFUSED);
            envelope.put_u8(match refusal {
                StreamRefusal::CommandStreamsFull => 1,
                StreamRefusal::UnknownApplication => 2,
                StreamRefusal::BeforeHello => 3,
                StreamRefusal::TicketRequired => 4,
                StreamRefusal::IdentityNotCurrent => 5,
            });
        }
        LinkMessage::StartOptions {
            request_id,
            arguments,
        } => {
            envelope.put_u8(TAG_START_OPTIONS);
            envelope.put_u64(request_id.0);
            return Ok(Some(arguments.as_bytes()));
        }
        LinkMessage::PageRequest(request) => {
            envelope.put_u8(TAG_PAGE_REQUEST);
            envelope.put_u64(request.request_id.0);
            envelope.put_session(&request.session)?;
            match &request.query {
                PageQuery::History { range } => {
                    envelope.put_u8(1);
                    match range {
                        PageRange::Newest { max_items } => {
                            envelope.put_u8(1);
                            envelope.put_u16(*max_items);
                        }
                        PageRange::Before {
                            cursor,
                            as_of,
                            max_items,
                        } => {
                            envelope.put_u8(2);
                            envelope.put_u64(cursor.0);
                            envelope.put_u64(as_of.0);
                            envelope.put_u16(*max_items);
                        }
                    }
                }
                PageQuery::Search { text } => {
                    envelope.put_u8(2);
                    envelope.put_text(text, MAX_SEARCH_TEXT_BYTES, "search text")?;
                }
                PageQuery::Inspect { event } => {
                    envelope.put_u8(3);
                    envelope.put_u64(event.0);
                }
                PageQuery::RouterCall { tool, .. } => {
                    envelope.put_u8(4);
                    envelope.put_u8(router_tool_code(*tool));
                }
            }
            envelope.put_focus(&request.focus)?;
            if let PageQuery::RouterCall { arguments, .. } = &request.query {
                return Ok(Some(arguments.as_bytes()));
            }
        }
        LinkMessage::PageItem(frame) => {
            envelope.put_u8(TAG_PAGE_ITEM);
            return Ok(Some(frame.as_bytes()));
        }
        LinkMessage::FollowPiece(piece) => {
            envelope.put_u8(TAG_FOLLOW_PIECE);
            envelope.put_u64(piece.frame_count);
            return Ok(Some(piece.frame.as_bytes()));
        }
        LinkMessage::PageEnd(end) => {
            envelope.put_u8(TAG_PAGE_END);
            match end {
                PageEnd::Whole { as_of, item_count } => {
                    envelope.put_u8(1);
                    envelope.put_u64(*as_of);
                    envelope.put_u32(*item_count);
                }
                PageEnd::Refused { reason } => {
                    envelope.put_u8(2);
                    envelope.put_u8(match reason {
                        PageRefusalReason::NotAdmitted => 1,
                        PageRefusalReason::UnknownSession => 2,
                        PageRefusalReason::BadRequest => 3,
                        PageRefusalReason::TicketRequired => 4,
                        PageRefusalReason::IdentityNotCurrent => 5,
                    });
                }
                PageEnd::Expired => envelope.put_u8(3),
                PageEnd::Cancelled => envelope.put_u8(4),
                PageEnd::Failed { reason } => {
                    envelope.put_u8(5);
                    envelope.put_u8(match reason {
                        PageFailureReason::RouterUnreachable => 1,
                        PageFailureReason::NoProgress => 2,
                        PageFailureReason::DeadlinePassed => 3,
                        PageFailureReason::BadFrame => 4,
                    });
                }
                PageEnd::Answered { item_count, reply } => {
                    envelope.put_u8(6);
                    envelope.put_u32(*item_count);
                    return Ok(Some(reply.as_bytes()));
                }
            }
        }
        LinkMessage::FollowRequest(request) => {
            envelope.put_u8(TAG_FOLLOW_REQUEST);
            envelope.put_session(&request.session)?;
            match request.start {
                FollowStart::Fresh => envelope.put_u8(1),
                FollowStart::After { position } => {
                    envelope.put_u8(2);
                    envelope.put_u64(position.0);
                }
            }
            envelope.put_focus(&request.focus)?;
        }
        LinkMessage::FollowEvent(event) => {
            envelope.put_u8(TAG_FOLLOW_EVENT);
            envelope.put_u64(event.event.0);
            envelope.put_u64(event.frame_count);
            return Ok(Some(event.frame.as_bytes()));
        }
        LinkMessage::FollowEnd(end) => {
            envelope.put_u8(TAG_FOLLOW_END);
            envelope.put_u8(follow_end_code(*end));
        }
        LinkMessage::PresentWorkspaceTicket(ticket) => {
            envelope.put_u8(TAG_PRESENT_WORKSPACE_TICKET);
            return Ok(Some(ticket.as_bytes()));
        }
        LinkMessage::WorkspaceTicketAccepted { grant_generation } => {
            envelope.put_u8(TAG_WORKSPACE_TICKET_ACCEPTED);
            envelope.put_u64(*grant_generation);
        }
        LinkMessage::WorkspaceTicketRefused(reason) => {
            envelope.put_u8(TAG_WORKSPACE_TICKET_REFUSED);
            envelope.put_u8(ticket_refusal_code(*reason));
        }
        LinkMessage::CommandCall(call) => {
            envelope.put_u8(TAG_COMMAND_CALL);
            envelope.put_u64(call.request_id.0);
            envelope.put_session(&call.session)?;
            envelope.put_u8(command_call_kind_code(call.kind));
            return Ok(Some(call.arguments.as_bytes()));
        }
        LinkMessage::CommandPiece(piece) => {
            envelope.put_u8(TAG_COMMAND_PIECE);
            envelope.put_u64(piece.request_id.0);
            envelope.put_session(&piece.session)?;
            envelope.put_text(&piece.stage_id, MAX_STAGE_ID_BYTES, "stage id")?;
            envelope.put_u32(piece.stage_seq);
            return Ok(Some(piece.payload.as_bytes()));
        }
        LinkMessage::CommandReply(reply) => {
            envelope.put_u8(TAG_COMMAND_REPLY);
            envelope.put_u64(reply.request_id.0);
            match &reply.outcome {
                CommandWireOutcome::Answered(router_reply) => {
                    envelope.put_u8(1);
                    return Ok(Some(router_reply.as_bytes()));
                }
                CommandWireOutcome::Refused(reason) => {
                    envelope.put_u8(2);
                    envelope.put_u8(command_refusal_code(*reason));
                }
                CommandWireOutcome::Unavailable => envelope.put_u8(3),
            }
        }
    }
    Ok(None)
}

#[derive(Default)]
struct EnvelopeWriter {
    bytes: Vec<u8>,
}

impl EnvelopeWriter {
    fn put_u8(&mut self, value: u8) {
        self.bytes.push(value);
    }
    fn put_u16(&mut self, value: u16) {
        self.bytes.extend_from_slice(&value.to_be_bytes());
    }
    fn put_u32(&mut self, value: u32) {
        self.bytes.extend_from_slice(&value.to_be_bytes());
    }
    fn put_u64(&mut self, value: u64) {
        self.bytes.extend_from_slice(&value.to_be_bytes());
    }
    fn put_text(
        &mut self,
        text: &str,
        max_bytes: usize,
        field: &'static str,
    ) -> Result<(), EncodeError> {
        if text.len() > max_bytes {
            return Err(EncodeError::FieldTooLong(field));
        }
        let len = u16::try_from(text.len()).map_err(|_| EncodeError::FieldTooLong(field))?;
        self.put_u16(len);
        self.bytes.extend_from_slice(text.as_bytes());
        Ok(())
    }
    fn put_session(&mut self, session: &SessionRef) -> Result<(), EncodeError> {
        self.put_text(&session.session_id, MAX_SESSION_ID_BYTES, "session id")?;
        self.put_u64(session.history);
        Ok(())
    }
    fn put_focus(&mut self, focus: &ScreenFocus) -> Result<(), EncodeError> {
        self.put_u64(focus.switch_number.0);
        self.put_session(&focus.session)
    }
}

#[cfg(test)]
#[path = "wire_frame_encoder_test.rs"]
mod wire_frame_encoder_test;

#[cfg(test)]
#[path = "wire_frame_round_trip_test.rs"]
mod wire_frame_round_trip_test;
