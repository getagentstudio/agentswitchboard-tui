//! The M3 link wire (M4): one list of messages, one table of classes, one set
//! of limits, read by both the gateway and the daemon.
//!
//! Types only, plus the framing codec both sides share. Items are carried as
//! the Router's frame bytes, which this crate never opens, so it needs
//! nothing from the Router (D12). There is no credit message (R19, D4).

pub mod classes;
pub mod codec;
pub mod endings;
pub mod limits;
pub mod messages;
pub mod page_stream;

pub use classes::OfferClass;
pub use codec::{
    EncodeError, FramingError, LinkFrameDecoder, NextFrame, decode_link_body, encode_link_frame,
};
pub use endings::{
    ControlRefusal, FollowEnd, PageEnd, PageFailureReason, PageRefusalReason, StreamRefusal,
};
pub use messages::{
    ApplicationTag, CURRENT_WIRE_VERSION, ConnectionNumber, EventNumber, FollowEvent,
    FollowRequest, FollowStart, LinkFrame, LinkMessage, OversizedRouterFrame, PageQuery, PageRange,
    PageRequest, RequestId, RouterFrame, ScreenFocus, SessionRef, StreamHeader, StreamKind,
    SwitchNumber, WireVersion,
};
pub use page_stream::{CheckedPage, PageStreamReader};
