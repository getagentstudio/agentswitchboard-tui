//! Framing on the link, reading side: a 4-byte big-endian length, then one
//! link body.
//!
//! A body is one envelope (at most 4 KiB, including its own 2-byte length)
//! followed by at most one Router frame (at most 512 KiB), so a body is at
//! most 516 KiB. A declared length over that is refused before any memory is
//! set aside for it, and an inner Router frame over 512 KiB is refused on its
//! own. A body larger than a stream's window is read in parts as it arrives.

use crate::read_endings::{
    ControlRefusal, PageEnd, PageFailureReason, PageRefusalReason, RouterReply, StreamRefusal,
    TicketRefusalReason,
};
use crate::wire_frame_encoder::{
    ENVELOPE_LENGTH_BYTES, TAG_COMMAND_CALL, TAG_COMMAND_PIECE, TAG_COMMAND_REPLY,
    TAG_CONTROL_REFUSED, TAG_FOLLOW_END, TAG_FOLLOW_EVENT, TAG_FOLLOW_PIECE, TAG_FOLLOW_REQUEST,
    TAG_HELLO, TAG_HELLO_ACCEPTED, TAG_PAGE_END, TAG_PAGE_ITEM, TAG_PAGE_REQUEST,
    TAG_PRESENT_WORKSPACE_TICKET, TAG_START_OPTIONS, TAG_STREAM_OPEN, TAG_STREAM_REFUSED,
    TAG_SWITCH, TAG_WORKSPACE_TICKET_ACCEPTED, TAG_WORKSPACE_TICKET_REFUSED, follow_end_from_code,
    router_tool_from_code, ticket_refusal_code,
};
use crate::wire_limits::{
    LENGTH_PREFIX_BYTES, MAX_ENVELOPE_BYTES, MAX_LINK_BODY_BYTES, MAX_ROUTER_FRAME_BYTES,
    MAX_WORKSPACE_TICKET_BYTES,
};
use crate::wire_messages::{
    ApplicationTag, ConnectionNumber, EventNumber, FollowEvent, FollowPiece, FollowRequest,
    FollowStart, LinkFrame, LinkMessage, MAX_SEARCH_TEXT_BYTES, PageQuery, PageRange, PageRequest,
    RequestId, RouterCallArguments, RouterFrame, StreamHeader, StreamKind, WireVersion,
    WorkspaceTicketBytes,
};
use wire_envelope_reader::EnvelopeReader;

/// Why bytes on a stream are not a checked frame. Kept apart from every
/// request's named ending and from a lost connection.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FramingError {
    #[error("declared link body of {declared} bytes exceeds the 516 KiB limit")]
    OversizedLinkBody { declared: usize },
    #[error("inner router frame of {len} bytes exceeds the 512 KiB limit")]
    OversizedInnerFrame { len: usize },
    #[error("envelope of {len} bytes exceeds the 4 KiB limit")]
    OversizedEnvelope { len: usize },
    #[error("malformed envelope: {0}")]
    MalformedEnvelope(&'static str),
    #[error("unknown message tag {0}")]
    UnknownMessageTag(u8),
    #[error("message not allowed on this stream: {0}")]
    UnexpectedMessage(&'static str),
    #[error("stream finished inside a frame ({received} of {expected} bytes)")]
    TruncatedFrame { received: usize, expected: usize },
    #[error("stream finished with no ending frame")]
    MissingEnding,
    #[error("ending frame not followed by a clean finish")]
    MissingFin,
    #[error("bytes after the ending frame")]
    TrailingBytesAfterEnding,
    #[error("a frame of {declared} bytes does not fit the {room} bytes left of the page's room")]
    OverPageRoom { declared: usize, room: usize },
    #[error("a whole page declares {declared} items and {received} arrived")]
    ItemCountMismatch { declared: u32, received: usize },
    #[error("workspace ticket of {len} bytes exceeds the 16 KiB limit")]
    OversizedWorkspaceTicket { len: usize },
    #[error("command arguments of {len} bytes exceed the 384 KiB inline bound")]
    OversizedCommand { len: usize },
    #[error("stage piece of {len} bytes exceeds the 16 KiB piece size")]
    OversizedStagePiece { len: usize },
}

/// The ticket refusal a wire code names, written by `ticket_refusal_code`.
fn ticket_refusal_from_code(code: u8) -> Option<TicketRefusalReason> {
    [
        TicketRefusalReason::Malformed,
        TicketRefusalReason::InvalidSignature,
        TicketRefusalReason::Expired,
        TicketRefusalReason::RevokedOrStaleFence,
        TicketRefusalReason::WrongTarget,
        TicketRefusalReason::IdentityNotCurrent,
        TicketRefusalReason::RefreshIdentityMismatch,
        TicketRefusalReason::AuthorityUnavailable,
    ]
    .into_iter()
    .find(|reason| ticket_refusal_code(*reason) == code)
}

/// The head of a body that says which connection it belongs to: the
/// envelope's length, the wire version and the connection number.
const FRAME_HEAD_BYTES: usize = ENVELOPE_LENGTH_BYTES + 2 + 8;

/// What the decoder is doing with the frame in progress.
#[derive(Debug, Default)]
enum FrameState {
    /// Reading the 4-byte length.
    #[default]
    Prefix,
    /// The whole body is set aside and filling.
    Reading { expected: usize },
    /// The body is larger than the room the caller has left: only its head
    /// is read, to see which connection it names.
    Head { declared: usize, room: usize },
    /// A body naming another connection: its bytes are passed over, never
    /// kept.
    Skipping { declared: usize, remaining: usize },
}

/// Takes up to `count` bytes off the front of `input`: all of it if shorter.
fn take_front<'bytes>(input: &mut &'bytes [u8], count: usize) -> &'bytes [u8] {
    let (front, rest) = input.split_at(count.min(input.len()));
    *input = rest;
    front
}

/// One step of reading frames.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NextFrame {
    Frame(LinkFrame),
    /// A frame larger than the room left that names another connection was
    /// passed over whole, with nothing of it set aside (R17).
    OtherConnectionSkipped,
}

/// Reads frames from one stream's bytes, in whatever parts they arrive.
///
/// The decoder sets aside exactly the declared body length only after the
/// 4-byte prefix has been checked against the 516 KiB limit, so an oversized
/// declaration is refused before any memory is reserved for it.
#[derive(Debug, Default)]
pub struct LinkFrameDecoder {
    prefix: [u8; LENGTH_PREFIX_BYTES],
    prefix_filled: usize,
    body: Vec<u8>,
    state: FrameState,
    largest_reservation: usize,
}

impl LinkFrameDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds bytes as they arrive and returns every frame they complete.
    pub fn feed(&mut self, mut input: &[u8]) -> Result<Vec<LinkFrame>, FramingError> {
        let mut frames = Vec::new();
        while let Some(step) = self.next_frame(&mut input, MAX_LINK_BODY_BYTES, None)? {
            if let NextFrame::Frame(frame) = step {
                frames.push(frame);
            }
        }
        Ok(frames)
    }

    /// Takes bytes from `input` until one frame completes, which it returns,
    /// or `input` is used up. A body over one link body is refused before
    /// any memory is set aside. A body larger than `room` is read only as
    /// far as its head: if it names a connection other than `current`, it
    /// is passed over without being kept; if it names `current` (or there is
    /// no current connection to compare), it is refused, so a caller can
    /// hold several frames within one budget.
    pub fn next_frame(
        &mut self,
        input: &mut &[u8],
        room: usize,
        current: Option<ConnectionNumber>,
    ) -> Result<Option<NextFrame>, FramingError> {
        while !input.is_empty() {
            match self.state {
                FrameState::Prefix => {
                    let unfilled = self
                        .prefix
                        .get_mut(self.prefix_filled..)
                        .unwrap_or_default();
                    let taken = take_front(input, unfilled.len());
                    if let Some(slots) = unfilled.get_mut(..taken.len()) {
                        slots.copy_from_slice(taken);
                    }
                    self.prefix_filled += taken.len();
                    if self.prefix_filled == LENGTH_PREFIX_BYTES {
                        self.begin_body(room, current)?;
                    }
                }
                FrameState::Reading { expected } => {
                    let taken = take_front(input, expected - self.body.len());
                    self.body.extend_from_slice(taken);
                    if self.body.len() == expected {
                        let body = std::mem::take(&mut self.body);
                        self.end_frame();
                        return decode_link_body(&body).map(|frame| Some(NextFrame::Frame(frame)));
                    }
                }
                FrameState::Head { declared, room } => {
                    let taken = take_front(input, FRAME_HEAD_BYTES - self.body.len());
                    self.body.extend_from_slice(taken);
                    if let Some(named) = self.body.last_chunk::<8>()
                        && self.body.len() == FRAME_HEAD_BYTES
                    {
                        // The head ends with the connection number it names.
                        let named = ConnectionNumber(u64::from_be_bytes(*named));
                        if current.is_none_or(|current| current == named) {
                            return Err(FramingError::OverPageRoom { declared, room });
                        }
                        self.body = Vec::new();
                        self.state = FrameState::Skipping {
                            declared,
                            remaining: declared - FRAME_HEAD_BYTES,
                        };
                        if declared == FRAME_HEAD_BYTES {
                            self.end_frame();
                            return Ok(Some(NextFrame::OtherConnectionSkipped));
                        }
                    }
                }
                FrameState::Skipping {
                    declared,
                    remaining,
                } => {
                    let remaining = remaining - take_front(input, remaining).len();
                    self.state = FrameState::Skipping {
                        declared,
                        remaining,
                    };
                    if remaining == 0 {
                        self.end_frame();
                        return Ok(Some(NextFrame::OtherConnectionSkipped));
                    }
                }
            }
        }
        Ok(None)
    }

    /// The length prefix is in: check the declared body and decide how much
    /// of it to set aside.
    fn begin_body(
        &mut self,
        room: usize,
        current: Option<ConnectionNumber>,
    ) -> Result<(), FramingError> {
        let declared = u32::from_be_bytes(self.prefix) as usize;
        if declared > MAX_LINK_BODY_BYTES {
            return Err(FramingError::OversizedLinkBody { declared });
        }
        if declared < ENVELOPE_LENGTH_BYTES {
            return Err(FramingError::MalformedEnvelope(
                "body shorter than envelope length",
            ));
        }
        if declared > room {
            if current.is_none() || declared < FRAME_HEAD_BYTES {
                return Err(FramingError::OverPageRoom { declared, room });
            }
            // Only the head is read: which connection does it name?
            self.body = Vec::with_capacity(FRAME_HEAD_BYTES);
            self.state = FrameState::Head { declared, room };
            return Ok(());
        }
        self.body = Vec::with_capacity(declared);
        self.largest_reservation = self.largest_reservation.max(declared);
        self.state = FrameState::Reading { expected: declared };
        Ok(())
    }

    fn end_frame(&mut self) {
        self.state = FrameState::Prefix;
        self.prefix_filled = 0;
    }

    /// True while a frame is partly read.
    pub fn has_partial_frame(&self) -> bool {
        self.prefix_filled > 0
    }

    /// Bytes this decoder holds for the frame in progress (tracked link memory).
    pub fn tracked_bytes(&self) -> usize {
        self.body.capacity() + LENGTH_PREFIX_BYTES
    }

    /// The largest body reservation this decoder ever made.
    pub fn largest_reservation(&self) -> usize {
        self.largest_reservation
    }

    /// Checks the stream finished cleanly between frames.
    pub fn finish(&self) -> Result<(), FramingError> {
        match self.state {
            FrameState::Reading { expected } => Err(FramingError::TruncatedFrame {
                received: self.body.len(),
                expected,
            }),
            FrameState::Head { declared, .. } => Err(FramingError::TruncatedFrame {
                received: self.body.len(),
                expected: declared,
            }),
            FrameState::Skipping {
                declared,
                remaining,
            } => Err(FramingError::TruncatedFrame {
                received: declared - remaining,
                expected: declared,
            }),
            FrameState::Prefix if self.prefix_filled > 0 => Err(FramingError::TruncatedFrame {
                received: self.prefix_filled,
                expected: LENGTH_PREFIX_BYTES,
            }),
            FrameState::Prefix => Ok(()),
        }
    }
}

/// Decodes one body (the bytes after the length prefix).
pub fn decode_link_body(body: &[u8]) -> Result<LinkFrame, FramingError> {
    if body.len() > MAX_LINK_BODY_BYTES {
        return Err(FramingError::OversizedLinkBody {
            declared: body.len(),
        });
    }
    let mut reader = EnvelopeReader { bytes: body };
    let envelope_len = usize::from(reader.u16()?);
    if envelope_len > MAX_ENVELOPE_BYTES {
        return Err(FramingError::OversizedEnvelope { len: envelope_len });
    }
    if envelope_len < ENVELOPE_LENGTH_BYTES || envelope_len > body.len() {
        return Err(FramingError::MalformedEnvelope(
            "envelope length out of range",
        ));
    }
    let (envelope_bytes, router_bytes) = body.split_at(envelope_len);
    if router_bytes.len() > MAX_ROUTER_FRAME_BYTES {
        return Err(FramingError::OversizedInnerFrame {
            len: router_bytes.len(),
        });
    }
    // The reader above already took the envelope's own length.
    let (_, envelope_fields) = envelope_bytes.split_at(ENVELOPE_LENGTH_BYTES);
    let mut envelope = EnvelopeReader {
        bytes: envelope_fields,
    };
    let version = WireVersion(envelope.u16()?);
    let connection = ConnectionNumber(envelope.u64()?);
    let tag = envelope.u8()?;
    let message = decode_message(tag, &mut envelope, router_bytes)?;
    if matches!(message, LinkMessage::StartOptions { .. }) && version.0 != 2 {
        return Err(FramingError::MalformedEnvelope(
            "start options require wire two",
        ));
    }
    if version.0 == 1 {
        match &message {
            LinkMessage::CommandCall(call)
                if call.kind == crate::CommandCallKind::SettingsChange =>
            {
                return Err(FramingError::MalformedEnvelope("unknown command kind"));
            }
            LinkMessage::PageRequest(request) if request.query.requires_v2() => {
                return Err(FramingError::MalformedEnvelope("unknown Router read tool"));
            }
            _ => {}
        }
    }
    if !envelope.bytes.is_empty() {
        return Err(FramingError::MalformedEnvelope("trailing envelope bytes"));
    }
    Ok(LinkFrame {
        version,
        connection,
        message,
    })
}

fn decode_message(
    tag: u8,
    envelope: &mut EnvelopeReader<'_>,
    router_bytes: &[u8],
) -> Result<LinkMessage, FramingError> {
    let carries_payload = matches!(
        tag,
        TAG_PAGE_ITEM
            | TAG_PAGE_END
            | TAG_START_OPTIONS
            | TAG_PAGE_REQUEST
            | TAG_FOLLOW_EVENT
            | TAG_FOLLOW_PIECE
            | TAG_PRESENT_WORKSPACE_TICKET
            | TAG_COMMAND_CALL
            | TAG_COMMAND_PIECE
            | TAG_COMMAND_REPLY
    );
    if !carries_payload && !router_bytes.is_empty() {
        return Err(FramingError::MalformedEnvelope(
            "router bytes on a message without a frame",
        ));
    }
    let router_frame = || {
        RouterFrame::new(router_bytes.to_vec())
            .map_err(|oversized| FramingError::OversizedInnerFrame { len: oversized.len })
    };
    Ok(match tag {
        TAG_STREAM_OPEN => {
            let application = match envelope.u8()? {
                1 => ApplicationTag::Sessions,
                _ => return Err(FramingError::MalformedEnvelope("unknown application tag")),
            };
            let kind = match envelope.u8()? {
                1 => StreamKind::Control,
                2 => StreamKind::LiveFollow,
                3 => StreamKind::Page,
                4 => StreamKind::Command,
                _ => return Err(FramingError::MalformedEnvelope("unknown stream kind")),
            };
            LinkMessage::StreamOpen(StreamHeader { application, kind })
        }
        TAG_HELLO => LinkMessage::Hello,
        TAG_HELLO_ACCEPTED => LinkMessage::HelloAccepted,
        TAG_CONTROL_REFUSED => match envelope.u8()? {
            1 => LinkMessage::ControlRefused(ControlRefusal::UnsupportedVersion {
                offered: envelope.u16()?,
                served: envelope.u16()?,
            }),
            _ => return Err(FramingError::MalformedEnvelope("unknown control refusal")),
        },
        TAG_SWITCH => LinkMessage::Switch(envelope.focus()?),
        TAG_STREAM_REFUSED => LinkMessage::StreamRefused(match envelope.u8()? {
            1 => StreamRefusal::CommandStreamsFull,
            2 => StreamRefusal::UnknownApplication,
            3 => StreamRefusal::BeforeHello,
            4 => StreamRefusal::TicketRequired,
            5 => StreamRefusal::IdentityNotCurrent,
            _ => return Err(FramingError::MalformedEnvelope("unknown stream refusal")),
        }),
        TAG_START_OPTIONS => LinkMessage::StartOptions {
            request_id: RequestId(envelope.u64()?),
            arguments: RouterCallArguments::new(router_bytes.to_vec())
                .ok_or(FramingError::MalformedEnvelope("invalid start options"))?,
        },
        TAG_PAGE_REQUEST => {
            let request_id = RequestId(envelope.u64()?);
            let session = envelope.session()?;
            let query = match envelope.u8()? {
                1 => PageQuery::History {
                    range: match envelope.u8()? {
                        1 => PageRange::Newest {
                            max_items: envelope.u16()?,
                        },
                        2 => PageRange::Before {
                            cursor: EventNumber(envelope.u64()?),
                            as_of: EventNumber(envelope.u64()?),
                            max_items: envelope.u16()?,
                        },
                        _ => return Err(FramingError::MalformedEnvelope("unknown page range")),
                    },
                },
                2 => PageQuery::Search {
                    text: envelope.text(MAX_SEARCH_TEXT_BYTES)?,
                },
                3 => PageQuery::Inspect {
                    event: EventNumber(envelope.u64()?),
                },
                4 => PageQuery::RouterCall {
                    tool: router_tool_from_code(envelope.u8()?)
                        .ok_or(FramingError::MalformedEnvelope("unknown router read tool"))?,
                    arguments: RouterCallArguments::new(router_bytes.to_vec()).ok_or(
                        FramingError::MalformedEnvelope("router call arguments out of range"),
                    )?,
                },
                _ => return Err(FramingError::MalformedEnvelope("unknown page query")),
            };
            if !matches!(query, PageQuery::RouterCall { .. }) && !router_bytes.is_empty() {
                return Err(FramingError::MalformedEnvelope(
                    "router bytes on a page request without a router call",
                ));
            }
            let focus = envelope.focus()?;
            LinkMessage::PageRequest(PageRequest {
                request_id,
                session,
                query,
                focus,
            })
        }
        TAG_PAGE_ITEM => LinkMessage::PageItem(router_frame()?),
        TAG_FOLLOW_PIECE => LinkMessage::FollowPiece(FollowPiece {
            frame_count: envelope.u64()?,
            frame: router_frame()?,
        }),
        TAG_PAGE_END => LinkMessage::PageEnd(page_end_with_payload(
            router_bytes,
            match envelope.u8()? {
                1 => PageEnd::Whole {
                    as_of: envelope.u64()?,
                    item_count: envelope.u32()?,
                },
                2 => PageEnd::Refused {
                    reason: match envelope.u8()? {
                        1 => PageRefusalReason::NotAdmitted,
                        2 => PageRefusalReason::UnknownSession,
                        3 => PageRefusalReason::BadRequest,
                        4 => PageRefusalReason::TicketRequired,
                        5 => PageRefusalReason::IdentityNotCurrent,
                        _ => return Err(FramingError::MalformedEnvelope("unknown refusal reason")),
                    },
                },
                3 => PageEnd::Expired,
                4 => PageEnd::Cancelled,
                5 => PageEnd::Failed {
                    reason: match envelope.u8()? {
                        1 => PageFailureReason::RouterUnreachable,
                        2 => PageFailureReason::NoProgress,
                        3 => PageFailureReason::DeadlinePassed,
                        4 => PageFailureReason::BadFrame,
                        _ => return Err(FramingError::MalformedEnvelope("unknown failure reason")),
                    },
                },
                6 => PageEnd::Answered {
                    item_count: envelope.u32()?,
                    reply: Box::new(RouterReply::new(router_bytes.to_vec()).ok_or(
                        FramingError::MalformedEnvelope("an answered ending with no reply"),
                    )?),
                },
                _ => return Err(FramingError::MalformedEnvelope("unknown page ending")),
            },
        )?),
        TAG_FOLLOW_REQUEST => {
            let session = envelope.session()?;
            let start = match envelope.u8()? {
                1 => FollowStart::Fresh,
                2 => FollowStart::After {
                    position: EventNumber(envelope.u64()?),
                },
                _ => return Err(FramingError::MalformedEnvelope("unknown follow start")),
            };
            let focus = envelope.focus()?;
            LinkMessage::FollowRequest(FollowRequest {
                session,
                start,
                focus,
            })
        }
        TAG_FOLLOW_EVENT => LinkMessage::FollowEvent(FollowEvent {
            event: EventNumber(envelope.u64()?),
            frame_count: envelope.u64()?,
            frame: router_frame()?,
        }),
        TAG_FOLLOW_END => LinkMessage::FollowEnd(
            follow_end_from_code(envelope.u8()?)
                .ok_or(FramingError::MalformedEnvelope("unknown follow ending"))?,
        ),
        TAG_PRESENT_WORKSPACE_TICKET => {
            // The bound is checked here, at the frame boundary, before the
            // daemon decodes or verifies anything of the ticket (R4, V3).
            if router_bytes.len() > MAX_WORKSPACE_TICKET_BYTES {
                return Err(FramingError::OversizedWorkspaceTicket {
                    len: router_bytes.len(),
                });
            }
            LinkMessage::PresentWorkspaceTicket(
                WorkspaceTicketBytes::new(router_bytes.to_vec())
                    .map_err(|_| FramingError::MalformedEnvelope("empty workspace ticket"))?,
            )
        }
        TAG_WORKSPACE_TICKET_ACCEPTED => LinkMessage::WorkspaceTicketAccepted {
            grant_generation: envelope.u64()?,
        },
        TAG_WORKSPACE_TICKET_REFUSED => LinkMessage::WorkspaceTicketRefused(
            ticket_refusal_from_code(envelope.u8()?)
                .ok_or(FramingError::MalformedEnvelope("unknown ticket refusal"))?,
        ),
        TAG_COMMAND_CALL | TAG_COMMAND_PIECE | TAG_COMMAND_REPLY => {
            wire_command_decoding::decode_command_message(tag, envelope, router_bytes)?
        }
        other => return Err(FramingError::UnknownMessageTag(other)),
    })
}

/// Only an answered ending carries bytes after its envelope (its reply).
fn page_end_with_payload(router_bytes: &[u8], end: PageEnd) -> Result<PageEnd, FramingError> {
    if !matches!(end, PageEnd::Answered { .. }) && !router_bytes.is_empty() {
        return Err(FramingError::MalformedEnvelope(
            "router bytes on a page ending without a reply",
        ));
    }
    Ok(end)
}

#[path = "wire_envelope_reader.rs"]
mod wire_envelope_reader;

#[path = "wire_command_decoding.rs"]
mod wire_command_decoding;

#[cfg(test)]
#[path = "wire_frame_decoder_test.rs"]
mod wire_frame_decoder_test;

#[cfg(test)]
#[path = "wire_ticket_frame_test.rs"]
mod wire_ticket_frame_test;
