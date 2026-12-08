//! Framing on the link: a 4-byte big-endian length, then one link body.
//!
//! A body is one envelope (at most 4 KiB, including its own 2-byte length)
//! followed by at most one Router frame (at most 512 KiB), so a body is at
//! most 516 KiB. A declared length over that is refused before any memory is
//! set aside for it, and an inner Router frame over 512 KiB is refused on its
//! own. A body larger than a stream's window is read in parts as it arrives.

use crate::endings::{
    ControlRefusal, FollowEnd, PageEnd, PageFailureReason, PageRefusalReason, StreamRefusal,
};
use crate::limits::{
    LENGTH_PREFIX_BYTES, MAX_ENVELOPE_BYTES, MAX_LINK_BODY_BYTES, MAX_ROUTER_FRAME_BYTES,
};
use crate::messages::{
    ApplicationTag, ConnectionNumber, EventNumber, FollowEvent, FollowRequest, FollowStart,
    LinkFrame, LinkMessage, MAX_SEARCH_TEXT_BYTES, MAX_SESSION_ID_BYTES, PageQuery, PageRange,
    PageRequest, RequestId, RouterFrame, ScreenFocus, SessionRef, StreamHeader, StreamKind,
    SwitchNumber, WireVersion,
};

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
}

/// Why a frame could not be encoded.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EncodeError {
    #[error("envelope of {len} bytes exceeds the 4 KiB limit")]
    OversizedEnvelope { len: usize },
    #[error("field too long: {0}")]
    FieldTooLong(&'static str),
}

const TAG_STREAM_OPEN: u8 = 1;
const TAG_HELLO: u8 = 2;
const TAG_HELLO_ACCEPTED: u8 = 3;
const TAG_CONTROL_REFUSED: u8 = 4;
const TAG_SWITCH: u8 = 5;
const TAG_STREAM_REFUSED: u8 = 6;
const TAG_PAGE_REQUEST: u8 = 7;
const TAG_PAGE_ITEM: u8 = 8;
const TAG_PAGE_END: u8 = 9;
const TAG_FOLLOW_REQUEST: u8 = 10;
const TAG_FOLLOW_EVENT: u8 = 11;
const TAG_FOLLOW_END: u8 = 12;

const ENVELOPE_LENGTH_BYTES: usize = 2;

/// Encodes one frame as its length prefix plus body.
pub fn encode_link_frame(frame: &LinkFrame) -> Result<Vec<u8>, EncodeError> {
    let mut envelope = EnvelopeWriter::default();
    envelope.put_u16(frame.version.0);
    envelope.put_u64(frame.connection.0);
    let router_frame = encode_message(&mut envelope, &frame.message)?;
    let envelope_len = ENVELOPE_LENGTH_BYTES + envelope.bytes.len();
    if envelope_len > MAX_ENVELOPE_BYTES {
        return Err(EncodeError::OversizedEnvelope { len: envelope_len });
    }
    let router_len = router_frame.map_or(0, RouterFrame::len);
    let body_len = envelope_len + router_len;
    let mut encoded = Vec::with_capacity(LENGTH_PREFIX_BYTES + body_len);
    // Both lengths are bounded above (516 KiB and 4 KiB), so they fit.
    encoded.extend_from_slice(&u32::try_from(body_len).unwrap_or(u32::MAX).to_be_bytes());
    encoded.extend_from_slice(
        &u16::try_from(envelope_len)
            .unwrap_or(u16::MAX)
            .to_be_bytes(),
    );
    encoded.extend_from_slice(&envelope.bytes);
    if let Some(router_frame) = router_frame {
        encoded.extend_from_slice(router_frame.as_bytes());
    }
    Ok(encoded)
}

fn encode_message<'message>(
    envelope: &mut EnvelopeWriter,
    message: &'message LinkMessage,
) -> Result<Option<&'message RouterFrame>, EncodeError> {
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
                StreamRefusal::CommandStreamReservedInM3 => 1,
                StreamRefusal::UnknownApplication => 2,
                StreamRefusal::BeforeHello => 3,
            });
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
            }
            envelope.put_focus(&request.focus)?;
        }
        LinkMessage::PageItem(frame) => {
            envelope.put_u8(TAG_PAGE_ITEM);
            return Ok(Some(frame));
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
            return Ok(Some(&event.frame));
        }
        LinkMessage::FollowEnd(end) => {
            envelope.put_u8(TAG_FOLLOW_END);
            envelope.put_u8(match end {
                FollowEnd::Continue => 1,
                FollowEnd::StartAgain => 2,
                FollowEnd::Stop => 3,
            });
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
                    let wanted = LENGTH_PREFIX_BYTES - self.prefix_filled;
                    let taken = wanted.min(input.len());
                    self.prefix[self.prefix_filled..self.prefix_filled + taken]
                        .copy_from_slice(&input[..taken]);
                    self.prefix_filled += taken;
                    *input = &input[taken..];
                    if self.prefix_filled == LENGTH_PREFIX_BYTES {
                        self.begin_body(room, current)?;
                    }
                }
                FrameState::Reading { expected } => {
                    let wanted = expected - self.body.len();
                    let taken = wanted.min(input.len());
                    self.body.extend_from_slice(&input[..taken]);
                    *input = &input[taken..];
                    if self.body.len() == expected {
                        let body = std::mem::take(&mut self.body);
                        self.end_frame();
                        return decode_link_body(&body).map(|frame| Some(NextFrame::Frame(frame)));
                    }
                }
                FrameState::Head { declared, room } => {
                    let wanted = FRAME_HEAD_BYTES - self.body.len();
                    let taken = wanted.min(input.len());
                    self.body.extend_from_slice(&input[..taken]);
                    *input = &input[taken..];
                    if self.body.len() == FRAME_HEAD_BYTES {
                        let mut named = [0; 8];
                        named.copy_from_slice(&self.body[ENVELOPE_LENGTH_BYTES + 2..]);
                        let named = ConnectionNumber(u64::from_be_bytes(named));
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
                    let taken = remaining.min(input.len());
                    *input = &input[taken..];
                    let remaining = remaining - taken;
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
    let mut envelope = EnvelopeReader {
        bytes: &envelope_bytes[ENVELOPE_LENGTH_BYTES..],
    };
    let version = WireVersion(envelope.u16()?);
    let connection = ConnectionNumber(envelope.u64()?);
    let tag = envelope.u8()?;
    let message = decode_message(tag, &mut envelope, router_bytes)?;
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
    let carries_router_frame = matches!(tag, TAG_PAGE_ITEM | TAG_FOLLOW_EVENT);
    if !carries_router_frame && !router_bytes.is_empty() {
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
            1 => StreamRefusal::CommandStreamReservedInM3,
            2 => StreamRefusal::UnknownApplication,
            3 => StreamRefusal::BeforeHello,
            _ => return Err(FramingError::MalformedEnvelope("unknown stream refusal")),
        }),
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
                _ => return Err(FramingError::MalformedEnvelope("unknown page query")),
            };
            let focus = envelope.focus()?;
            LinkMessage::PageRequest(PageRequest {
                request_id,
                session,
                query,
                focus,
            })
        }
        TAG_PAGE_ITEM => LinkMessage::PageItem(router_frame()?),
        TAG_PAGE_END => LinkMessage::PageEnd(match envelope.u8()? {
            1 => PageEnd::Whole {
                as_of: envelope.u64()?,
                item_count: envelope.u32()?,
            },
            2 => PageEnd::Refused {
                reason: match envelope.u8()? {
                    1 => PageRefusalReason::NotAdmitted,
                    2 => PageRefusalReason::UnknownSession,
                    3 => PageRefusalReason::BadRequest,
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
            _ => return Err(FramingError::MalformedEnvelope("unknown page ending")),
        }),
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
        TAG_FOLLOW_END => LinkMessage::FollowEnd(match envelope.u8()? {
            1 => FollowEnd::Continue,
            2 => FollowEnd::StartAgain,
            3 => FollowEnd::Stop,
            _ => return Err(FramingError::MalformedEnvelope("unknown follow ending")),
        }),
        other => return Err(FramingError::UnknownMessageTag(other)),
    })
}

struct EnvelopeReader<'bytes> {
    bytes: &'bytes [u8],
}

impl<'bytes> EnvelopeReader<'bytes> {
    fn take(&mut self, count: usize) -> Result<&'bytes [u8], FramingError> {
        if self.bytes.len() < count {
            return Err(FramingError::MalformedEnvelope("envelope ends early"));
        }
        let (taken, rest) = self.bytes.split_at(count);
        self.bytes = rest;
        Ok(taken)
    }
    fn u8(&mut self) -> Result<u8, FramingError> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, FramingError> {
        let mut value = [0; 2];
        value.copy_from_slice(self.take(2)?);
        Ok(u16::from_be_bytes(value))
    }
    fn u32(&mut self) -> Result<u32, FramingError> {
        let mut value = [0; 4];
        value.copy_from_slice(self.take(4)?);
        Ok(u32::from_be_bytes(value))
    }
    fn u64(&mut self) -> Result<u64, FramingError> {
        let mut value = [0; 8];
        value.copy_from_slice(self.take(8)?);
        Ok(u64::from_be_bytes(value))
    }
    fn text(&mut self, max_bytes: usize) -> Result<String, FramingError> {
        let len = usize::from(self.u16()?);
        if len > max_bytes {
            return Err(FramingError::MalformedEnvelope("text field too long"));
        }
        String::from_utf8(self.take(len)?.to_vec())
            .map_err(|_| FramingError::MalformedEnvelope("text field is not UTF-8"))
    }
    fn session(&mut self) -> Result<SessionRef, FramingError> {
        Ok(SessionRef {
            session_id: self.text(MAX_SESSION_ID_BYTES)?,
            history: self.u64()?,
        })
    }
    fn focus(&mut self) -> Result<ScreenFocus, FramingError> {
        Ok(ScreenFocus {
            switch_number: SwitchNumber(self.u64()?),
            session: self.session()?,
        })
    }
}

#[cfg(test)]
#[path = "codec_test.rs"]
mod codec_test;
