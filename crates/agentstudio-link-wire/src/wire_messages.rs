//! Every message on the link (R17, R19, M4). Each item travels as the
//! Router's frame bytes, which this crate never opens (R5). No message grants,
//! spends or repays an allowance (R19, D4).

use crate::command_messages::{
    CommandArguments, CommandCallKind, CommandWireOutcome, StagePieceBytes,
};
use crate::read_endings::{ControlRefusal, FollowEnd, PageEnd, StreamRefusal, TicketRefusalReason};
use crate::wire_limits::{MAX_ROUTER_FRAME_BYTES, MAX_WORKSPACE_TICKET_BYTES};

pub use crate::wire_version::WireVersion;

/// The version offered on a new link. A daemon also accepts versions one and two.
pub const CURRENT_WIRE_VERSION: WireVersion = WireVersion(3);

/// The gateway's number for one connection; only data naming the current
/// number is let through (M5, R33).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ConnectionNumber(pub u64);

/// A session and which history of it (its attachment generation).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionRef {
    pub session_id: String,
    pub history: u64,
}

/// The longest session id the envelope carries.
pub const MAX_SESSION_ID_BYTES: usize = 256;

/// An event number in a session's history (a cut, or a follow position).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EventNumber(pub u64);

/// The screen's switch number; it only goes up, and the daemon applies the
/// highest it has seen (R10).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SwitchNumber(pub u64);

/// The gateway's id for one page, search or inspect request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RequestId(pub u64);

/// Which session is on the screen, carried by every request and every switch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenFocus {
    pub switch_number: SwitchNumber,
    pub session: SessionRef,
}

/// The application a stream belongs to, so the link can carry more than one
/// application; sessions is the first (R17, requirement 14).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ApplicationTag {
    Sessions,
}

/// The stream kinds. Command carries the M4 command messages; until the
/// daemon serves them, a command stream is refused (R17).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StreamKind {
    Control,
    LiveFollow,
    Page,
    Command,
}

/// The first frame on every stream the gateway opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamHeader {
    pub application: ApplicationTag,
    pub kind: StreamKind,
}

/// What a page-kind call asks for: a history page, a search or an inspect.
/// Search and inspect are finite calls on their own page-kind stream,
/// counted in the same limits as pages (R30).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageQuery {
    History {
        range: PageRange,
    },
    Search {
        text: String,
    },
    Inspect {
        event: EventNumber,
    },
    /// One of the Router's own read calls (gw/DEL-02): the daemon makes it
    /// with the arguments as given, adding the address and read version it
    /// owns, and answers with the reply's items and one reply frame.
    RouterCall {
        tool: RouterReadTool,
        arguments: RouterCallArguments,
    },
}

/// The Router read tools a page-kind call may name (`/mcp/session`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RouterReadTool {
    Page,
    Search,
    Inspect,
    WaitingApprovals,
    Capabilities,
    StartOptions,
    FilesFind,
    AccountOptions,
}
impl PageQuery {
    pub fn min_wire_version(&self) -> WireVersion {
        WireVersion(match self {
            Self::RouterCall {
                tool: RouterReadTool::AccountOptions,
                ..
            } => 3,
            Self::RouterCall {
                tool:
                    RouterReadTool::Capabilities
                    | RouterReadTool::StartOptions
                    | RouterReadTool::FilesFind,
                ..
            } => 2,
            _ => 1,
        })
    }
}

/// The longest Router call arguments the link carries: the link's search
/// text limit, so every ask the gateway keeps stays inside A6's 3 MiB (R14).
/// A search whose arguments do not fit is refused at the gateway, never cut.
pub const MAX_ROUTER_CALL_ARGUMENTS_BYTES: usize = MAX_SEARCH_TEXT_BYTES;

/// A Router read call's arguments: its request object as JSON without the
/// address and read version, which the daemon supplies. Carried after the
/// envelope like a Router frame, as bytes the link never opens.
#[derive(Clone, PartialEq, Eq)]
pub struct RouterCallArguments(Vec<u8>);

impl RouterCallArguments {
    /// Wraps arguments, refusing empty ones or ones over the limit.
    pub fn new(bytes: Vec<u8>) -> Option<Self> {
        (!bytes.is_empty() && bytes.len() <= MAX_ROUTER_CALL_ARGUMENTS_BYTES).then_some(Self(bytes))
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl std::fmt::Debug for RouterCallArguments {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "RouterCallArguments({} bytes)", self.0.len())
    }
}

/// The longest search text the envelope carries.
pub const MAX_SEARCH_TEXT_BYTES: usize = 1024;

/// Which part of the history a page covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageRange {
    /// The newest page at the newest cut.
    Newest { max_items: u16 },
    /// The page before `cursor`, at the cut `as_of`.
    Before {
        cursor: EventNumber,
        as_of: EventNumber,
        max_items: u16,
    },
}

/// A page-kind request, sent up on its own page stream (D13).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageRequest {
    pub request_id: RequestId,
    pub session: SessionRef,
    pub query: PageQuery,
    pub focus: ScreenFocus,
}

/// Where a live follow attempt starts. Why the gateway chose the position
/// (a new witnessed baseline, a certified continuation or a re-read of a
/// missing stretch) is the follow machine's business, not the wire's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FollowStart {
    /// From the newest event on.
    Fresh,
    /// The events after `position`, each once and in order.
    After { position: EventNumber },
}

/// The opening request on a live follow stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FollowRequest {
    pub session: SessionRef,
    pub start: FollowStart,
    pub focus: ScreenFocus,
}

/// One Router frame carried as bytes the link never opens (R5).
#[derive(Clone, PartialEq, Eq)]
pub struct RouterFrame(Vec<u8>);

impl RouterFrame {
    /// Wraps the Router's bytes, refusing a frame over the frame limit; it is
    /// never cut or split (R5).
    pub fn new(bytes: Vec<u8>) -> Result<Self, OversizedRouterFrame> {
        if bytes.len() > MAX_ROUTER_FRAME_BYTES {
            return Err(OversizedRouterFrame { len: bytes.len() });
        }
        Ok(Self(bytes))
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Debug for RouterFrame {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "RouterFrame({} bytes)", self.0.len())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("router frame of {len} bytes exceeds the frame limit")]
pub struct OversizedRouterFrame {
    pub len: usize,
}

/// Central's encoded workspace ticket, carried as bytes the link never
/// opens: present, and at most `MAX_WORKSPACE_TICKET_BYTES` (pq-cryptography
/// R4). The daemon decodes and verifies it; the wire only bounds it.
#[derive(Clone, PartialEq, Eq)]
pub struct WorkspaceTicketBytes(Vec<u8>);

impl WorkspaceTicketBytes {
    /// Wraps a ticket, refusing an empty one or one over the ticket limit.
    pub fn new(bytes: Vec<u8>) -> Result<Self, InvalidWorkspaceTicket> {
        if bytes.is_empty() {
            return Err(InvalidWorkspaceTicket::Empty);
        }
        if bytes.len() > MAX_WORKSPACE_TICKET_BYTES {
            return Err(InvalidWorkspaceTicket::Oversized { len: bytes.len() });
        }
        Ok(Self(bytes))
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Always false: an empty ticket is never made.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Debug for WorkspaceTicketBytes {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "WorkspaceTicketBytes({} bytes)", self.0.len())
    }
}

/// Why bytes are not a workspace ticket the link carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum InvalidWorkspaceTicket {
    #[error("workspace ticket is empty")]
    Empty,
    #[error("workspace ticket of {len} bytes exceeds the 16 KiB limit")]
    Oversized { len: usize },
}

/// One live event on a follow: its event number, the follow's own frame
/// count (a gap is a break in this count, R12) and the Router's frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FollowEvent {
    pub event: EventNumber,
    pub frame_count: u64,
    pub frame: RouterFrame,
}

/// One unsaved piece of live text on a follow (the Router's whole open text
/// or a text addition): it has no event number of its own, so it is ordered
/// only by the follow's frame count, shared with the saved events (R7, R12).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FollowPiece {
    pub frame_count: u64,
    pub frame: RouterFrame,
}

/// Gateway to daemon: one command call (M4). The request id is the link's
/// own number for this call; the action's lasting request id travels inside
/// the Router arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandCall {
    pub request_id: RequestId,
    pub session: SessionRef,
    pub kind: CommandCallKind,
    pub arguments: CommandArguments,
}

/// Gateway to daemon: one piece of an open stage, numbered from 0 with no
/// gap (R50, D18).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandPiece {
    pub request_id: RequestId,
    pub session: SessionRef,
    pub stage_id: String,
    pub stage_seq: u32,
    pub payload: StagePieceBytes,
}

/// Daemon to gateway: the one ending of a command call or a piece.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandReply {
    pub request_id: RequestId,
    pub outcome: CommandWireOutcome,
}

/// Every message on the link. The list has no grant, credit, debit or
/// repayment message (R19).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkMessage {
    /// First frame on a stream the gateway opens.
    StreamOpen(StreamHeader),
    /// Gateway to daemon on the control stream: the first message.
    Hello,
    /// Daemon to gateway: the hello's version is served.
    HelloAccepted,
    /// Daemon to gateway on the control stream, before any request.
    ControlRefused(ControlRefusal),
    /// Gateway to daemon on the control stream.
    Switch(ScreenFocus),
    /// Daemon to gateway: this stream is refused at its header.
    StreamRefused(StreamRefusal),
    StartOptions {
        request_id: RequestId,
        arguments: RouterCallArguments,
    },
    PageRequest(PageRequest),
    PageItem(RouterFrame),
    PageEnd(PageEnd),
    FollowRequest(FollowRequest),
    FollowEvent(FollowEvent),
    FollowPiece(FollowPiece),
    FollowEnd(FollowEnd),
    /// Gateway to daemon on the control stream, after the hello is accepted
    /// and the far end proved its key: Central's ticket, first or refreshed.
    PresentWorkspaceTicket(WorkspaceTicketBytes),
    /// Daemon to gateway: the ticket verified; reads may begin.
    WorkspaceTicketAccepted {
        grant_generation: u64,
    },
    /// Daemon to gateway: the ticket was refused, with the reason.
    WorkspaceTicketRefused(TicketRefusalReason),
    /// Gateway to daemon on a command stream (M4): one command call.
    CommandCall(CommandCall),
    /// Gateway to daemon on a command stream: one piece of a staged prompt.
    CommandPiece(CommandPiece),
    /// Daemon to gateway on a command stream: the call's one ending.
    CommandReply(CommandReply),
}

/// One frame on the link: every message names its wire version and
/// connection (R17).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkFrame {
    pub version: WireVersion,
    pub connection: ConnectionNumber,
    pub message: LinkMessage,
}
