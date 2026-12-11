//! What the daemon side counts for checks: memory, refusals, the order and
//! size of history writes, accepted page bytes and finishes, and the
//! workspace tickets and reads its authority admitted, refused or cut.

use std::collections::BTreeMap;

use agentstudio_link_wire::{ConnectionNumber, FramingError, RequestId, TicketRefusalReason};

/// Counters a check can read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DaemonStats {
    pub tracked_bytes: usize,
    pub peak_tracked_bytes: usize,
    pub refused_versions: u64,
    /// Command streams refused at their header: before the hello, without
    /// an accepted ticket, or past the upward slots.
    pub refused_commands: u64,
    /// Command calls and stage pieces read off command streams (M4).
    pub command_calls_taken: u64,
    pub command_pieces_taken: u64,
    /// Calls and pieces the ticket gate refused before the source was asked.
    pub commands_refused_at_admission: u64,
    /// Command replies queued on their streams.
    pub command_replies_written: u64,
    pub stale_frames_dropped: u64,
    pub follows_cut_off: u64,
    pub follows_opened: u64,
    /// Live events the daemon took from its source, whether or not a follow
    /// still wanted them: a check counts the turns traffic arrived in by it.
    pub live_events_taken: u64,
    /// Every history write's size, to check pieces stay at 16 KiB or less.
    pub largest_history_write: usize,
    /// History writes since the last applied switch, in order: the first
    /// `OFFERED_ORDER_KEPT`, which is what a switch's order is read from.
    pub offered_order: Vec<HistoryWrite>,
    /// History writes since the last applied switch past `OFFERED_ORDER_KEPT`,
    /// counted, not kept.
    pub history_writes_unrecorded: u64,
    /// Streams the daemon holds now: open ones and those still finishing.
    /// A stream it is done with is let go, so this stays near the streams
    /// open at once however many pages a connection serves (R14).
    pub streams_held: usize,
    /// Page sessions the daemon holds now, one per page stream it holds.
    pub page_sessions_held: usize,
    /// The switch number the offers follow now, once any was applied.
    pub applied_switch: Option<u64>,
    /// History bytes offered to the transport, in all, counted when the
    /// offer machine chose the write (before the transport took any of it).
    pub history_bytes_offered: u64,
    /// Page bytes the transport accepted, per request: counted only after
    /// `stream_send` returned them as written, so it grows only while that
    /// page's stream and the connection have credit.
    pub history_bytes_accepted: BTreeMap<RequestId, u64>,
    /// Page streams whose last byte and clean finish the transport
    /// accepted, in order, with the connection each was on.
    pub page_finishes: Vec<PageFinish>,
    /// Workspace tickets verified and installed (first and refreshed).
    pub tickets_accepted: u64,
    /// Workspace tickets refused, and the last reason.
    pub tickets_refused: u64,
    pub last_ticket_refusal: Option<TicketRefusalReason>,
    /// Page and follow streams refused at their header because no ticket
    /// was accepted yet, or this daemon's identity is no longer current.
    pub streams_refused_by_ticket: u64,
    /// The connection the last accepted ticket was presented on.
    pub last_ticket_connection: Option<ConnectionNumber>,
    /// Page and follow requests the ticket gate admitted.
    pub reads_admitted: u64,
    /// Page and follow requests refused at admission, before any read.
    pub reads_refused_at_admission: u64,
    /// Admitted reads cut at release: nothing more of them left.
    pub reads_cut_at_release: u64,
    /// Follow bytes the transport accepted, in all: counted only after
    /// `stream_send` returned them as written.
    pub live_bytes_accepted: u64,
    /// The application close code the gateway last closed with.
    pub last_peer_close_code: Option<u64>,
    /// Streams whose bytes failed framing (an oversized ticket among them):
    /// refused at the frame boundary, before any message was acted on.
    pub frames_refused: u64,
    /// The last framing refusal, as the decoder named it.
    pub last_frame_refusal: Option<FramingError>,
}

/// A page stream the daemon finished: the transport accepted its last byte
/// and its clean finish on this connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageFinish {
    pub connection: Option<ConnectionNumber>,
    pub request: RequestId,
}

/// One history write as the daemon made it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryWrite {
    pub stream_id: u64,
    /// The page request the stream serves: which session's page a
    /// switch's order is read for, whatever rank the write was made in.
    pub request: Option<RequestId>,
    /// The write belonged to the session on the screen when it was made.
    pub on_screen: bool,
    pub bytes: usize,
}
