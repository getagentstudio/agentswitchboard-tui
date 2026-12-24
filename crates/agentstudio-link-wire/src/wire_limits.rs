//! The link's fixed limits, written once and read by both the gateway and the
//! daemon (R14, A6, `m3-part-2-the-link.html#limits`). M3's limits are fixed;
//! limits that adapt to the path belong to Hardening (gw/DEL-06).

use std::time::Duration;

const KIB: usize = 1024;
const MIB: usize = 1024 * KIB;

/// The largest item the Router hands on (R16, session-stream D22).
pub const MAX_ITEM_BYTES: usize = 384 * KIB;
/// The largest Router frame, which carries one item (R5).
pub const MAX_ROUTER_FRAME_BYTES: usize = 512 * KIB;
/// The largest link envelope: the message kind and every field naming what
/// the message belongs to (R17).
pub const MAX_ENVELOPE_BYTES: usize = 4 * KIB;
/// The largest link body after its length prefix: one envelope plus one
/// Router frame.
pub const MAX_LINK_BODY_BYTES: usize = MAX_ENVELOPE_BYTES + MAX_ROUTER_FRAME_BYTES;
/// The largest workspace ticket `PresentWorkspaceTicket` carries: Central's
/// encoded ticket cap (pq-cryptography R4, V3). It travels after the
/// envelope, like a Router frame, never inside the 4 KiB envelope.
pub const MAX_WORKSPACE_TICKET_BYTES: usize = 16 * KIB;
/// The application close code for a connection whose peer identity is no
/// longer current: superseded, expired, or the machine is syncing (R40).
pub const IDENTITY_NOT_CURRENT_CLOSE_CODE: u64 = 0xe01;

// A ticket frame fits one link body, so the decoder reads it whole and
// refuses an oversized ticket at the frame boundary, before any decode.
const _: () = assert!(MAX_WORKSPACE_TICKET_BYTES <= MAX_ROUTER_FRAME_BYTES);
/// The length prefix in front of every link body, big-endian.
pub const LENGTH_PREFIX_BYTES: usize = 4;
/// Room set aside per page being read or handed over: one whole link body.
/// The items a page has assembled plus the frame being read never exceed it
/// (A13: a page is at most 512 KiB of items, or one item at the item limit
/// alone; R14).
pub const PAGE_ROOM_BYTES: usize = MAX_LINK_BODY_BYTES;

/// Window per stream, at start and at most; never grows.
pub const STREAM_WINDOW_BYTES: u64 = 64 * KIB as u64;
/// Window per connection, at start and at most; never grows.
pub const CONNECTION_WINDOW_BYTES: u64 = MIB as u64;
/// What is left for control and live text once renewals settle (A21:
/// W/2 - P with P = unread page and follow streams); follows from the
/// limits, never a counter.
pub const CONTROL_RESERVE_FLOOR_BYTES: u64 = 128 * KIB as u64;
/// Largest single write of history (a page piece) per offer turn.
pub const OFFER_PIECE_BYTES: usize = 16 * KIB;

/// Page streams read at a time (page, search and inspect all count, R30).
pub const PAGE_READING_SLOTS: usize = 3;
/// Page streams being abandoned at a time; six still not gone after the
/// release time count as a lost connection.
pub const PAGE_ABANDONING_SLOTS: usize = 6;
/// Live follows: one live and one closing.
pub const LIVE_FOLLOW_SLOTS: usize = 2;
/// Upward streams unread at once (M4 commands; reserved in M3).
pub const UPWARD_STREAM_SLOTS: usize = 4;

/// Bidirectional stream numbers quiche hands out at the start.
pub const INITIAL_BIDI_STREAMS: u64 = 32;

/// The link's own tracked memory on the gateway (A6).
pub const GATEWAY_TRACKED_MEMORY_BYTES: usize = 3 * MIB;
/// The link's own tracked memory on the daemon, commands included (A6).
pub const DAEMON_TRACKED_MEMORY_BYTES: usize = 4 * MIB + MIB / 2;
/// The queue from the gateway to the screen (A6 counts it in the gateway's
/// 3 MiB): a hard ceiling no output passes. A checked page the queue cannot
/// take waits in its own page room, and live text and control frames stay in
/// the transport, until the screen takes what is queued.
pub const GATEWAY_OUTPUT_QUEUE_BYTES: usize = 768 * KIB;
/// Page, search and inspect asks the gateway holds at once, counting every
/// ask not yet ended and every ending not yet in the queue to the screen. An
/// ask past it is not taken, so the endings the link owes stay bounded (R14,
/// R17).
pub const GATEWAY_PAGE_ASKS_IN_FLIGHT: usize = 64;
/// The top of the queue to the screen, kept for what the link itself owes it
/// (page endings, a lost connection, follow effects): pages, live text and
/// control frames are taken in only below it.
pub const GATEWAY_OUTPUT_RESERVE_BYTES: usize = 64 * KIB;

// The gateway's parts fit A6's 3 MiB: three page rooms (reading or waiting
// to be handed on), one live frame being read, and the queue to the screen.
const _: () = assert!(
    PAGE_READING_SLOTS * PAGE_ROOM_BYTES + MAX_LINK_BODY_BYTES + GATEWAY_OUTPUT_QUEUE_BYTES
        <= GATEWAY_TRACKED_MEMORY_BYTES
);
// An empty queue always takes a whole page (plus the output around it) below
// the reserve, so a waiting page never waits for room that cannot come.
const _: () =
    assert!(GATEWAY_OUTPUT_QUEUE_BYTES - GATEWAY_OUTPUT_RESERVE_BYTES > PAGE_ROOM_BYTES + 4 * KIB);
// Live text is read only while the queue has room below the reserve for one
// more whole frame.
const _: () = assert!(
    GATEWAY_OUTPUT_QUEUE_BYTES - GATEWAY_OUTPUT_RESERVE_BYTES > MAX_LINK_BODY_BYTES + 4 * KIB
);

/// How many live offers the on-screen session's live text may take in a row
/// before its ready page gets the next usable turn (A29).
pub const LIVE_OFFERS_BEFORE_PAGE_TURN: u32 = 4;

/// Release time for an abandoned stream (A9).
pub const RELEASE_TIME: Duration = Duration::from_secs(2);
/// A follow's attempt to get its first frame (A20).
pub const FOLLOW_FIRST_FRAME_LIMIT: Duration = Duration::from_secs(5);
/// Opening a follow in all, across reconnects (A20).
pub const FOLLOW_OPEN_LIMIT: Duration = Duration::from_secs(30);
/// A page request in all, across reconnects (A9, R18).
pub const PAGE_DEADLINE: Duration = Duration::from_secs(30);
/// A page that makes no progress for this long has failed (R18).
pub const PAGE_NO_PROGRESS_LIMIT: Duration = PAGE_DEADLINE;
/// A live follow the gateway stops reading for this long is cut off by the
/// daemon (R14 case "a reader that stops for a minute").
pub const STALLED_FOLLOW_CUTOFF: Duration = Duration::from_secs(30);

/// The bound on each upward command call: an inline command, a stage's
/// begin, each piece, its finalize and a status question (A17, R44). It
/// bounds one call, never a whole upload.
pub const COMMAND_CALL_LIMIT: Duration = Duration::from_secs(10);
/// Provider-backed session actions can take a full minute to answer.
pub const LONG_COMMAND_GATEWAY_BUDGET: Duration = Duration::from_secs(65);
/// The largest command that goes up inline in one frame; a larger prompt
/// goes in pieces (A19, R50, D18). Matches the Router's item limit.
pub const COMMAND_INLINE_MAX_BYTES: usize = MAX_ITEM_BYTES;
/// The largest piece of a staged prompt (R50, D18): the same size as a piece
/// of history, so an upload never holds rank 1 back by more than one piece.
pub const STAGE_PIECE_MAX_BYTES: usize = OFFER_PIECE_BYTES;
/// The ceiling on a stage's expiry (A36, a candidate): the Router sets each
/// stage's expiry at begin, and the gateway never waits past this.
pub const STAGE_EXPIRY_LIMIT: Duration = Duration::from_secs(300);
/// The waiting list's entry cap per session (A18, session-stream A20).
pub const COMMAND_QUEUE_MAX_ENTRIES: usize = 32;
/// The waiting list's byte cap per session (A18, session-stream A20).
pub const COMMAND_QUEUE_MAX_BYTES: usize = 4 * MIB;

// An inline command and a stage piece each travel as one link body.
const _: () = assert!(COMMAND_INLINE_MAX_BYTES <= MAX_ROUTER_FRAME_BYTES);
const _: () = assert!(STAGE_PIECE_MAX_BYTES <= COMMAND_INLINE_MAX_BYTES);

#[cfg(test)]
#[path = "wire_limits_test.rs"]
mod wire_limits_test;
