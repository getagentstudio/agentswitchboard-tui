//! The M3 link wire (M4): one list of messages, one table of classes, one set
//! of limits, read by both the gateway and the daemon.
//!
//! Types only, plus the framing both sides share (`wire_frame_encoder`,
//! `wire_frame_decoder`). Items are carried as
//! the Router's frame bytes, which this crate never opens, so it needs
//! nothing from the Router (D12). There is no credit message (R19, D4).

pub mod page_stream;
pub mod read_endings;
pub mod stream_classes;
pub mod wire_frame_decoder;
pub mod wire_frame_encoder;
pub mod wire_limits;
pub mod wire_messages;
#[cfg(test)]
mod wire_test_generators;

pub use page_stream::{CheckedPage, PageStreamReader};
pub use read_endings::{
    ControlRefusal, FollowEnd, PageEnd, PageFailureReason, PageRefusalReason, RouterReply,
    StreamRefusal, TicketRefusalReason,
};
pub use stream_classes::OfferClass;
pub use wire_frame_decoder::{FramingError, LinkFrameDecoder, NextFrame, decode_link_body};
pub use wire_frame_encoder::{EncodeError, encode_link_frame};
pub use wire_messages::{
    ApplicationTag, CURRENT_WIRE_VERSION, ConnectionNumber, EventNumber, FollowEvent, FollowPiece,
    FollowRequest, FollowStart, InvalidWorkspaceTicket, LinkFrame, LinkMessage,
    MAX_ROUTER_CALL_ARGUMENTS_BYTES, OversizedRouterFrame, PageQuery, PageRange, PageRequest,
    RequestId, RouterCallArguments, RouterFrame, RouterReadTool, ScreenFocus, SessionRef,
    StreamHeader, StreamKind, SwitchNumber, WireVersion, WorkspaceTicketBytes,
};
