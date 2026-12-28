//! What the daemon link asks of the source behind it: the scripted stand-in
//! for the Router in the link's own tests, and the daemon's Router bridge
//! (M10) in production.
//!
//! Each connection the daemon accepts has its own `LinkSerial`, so a source
//! tells apart two connections' reads even when a retried request keeps its
//! id across them. A source that answers later (the Router bridge, whose
//! reads are network calls) returns `SourcePage::answered_later` and hands
//! the answer back with `DaemonCommand::AnswerPage`; every read and follow
//! the link stops, for any reason, reaches the source as a cancel, so no
//! upstream read keeps running for a stream that is gone (R9, M10).

use agentstudio_link_wire::{
    CommandCall, CommandPiece, CommandWireOutcome, EventNumber, PageEnd, PageRequest, RequestId,
    RouterFrame, SessionRef, WorkspaceTicketBytes,
};
use workspace_capability_ticket::WorkspaceId;

/// A follow can distinguish an incomplete directory from a definitive absence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceBinding {
    Unavailable,
    Ready(Option<WorkspaceId>),
}

/// The daemon's own number for one accepted connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LinkSerial(pub u64);

/// One command call or stage piece (M4): the connection it is on and the
/// link's number for it, which never outlives that connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CommandKey {
    pub link: LinkSerial,
    pub request: RequestId,
}

/// How the source answers a command call or piece the daemon admitted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandAnswer {
    /// The ending, now.
    Now(CommandWireOutcome),
    /// Later, with `DaemonCommand::AnswerCommand` (the Router bridge, whose
    /// calls are network calls).
    Later,
}

/// One page-kind read: the connection it is on and its request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ReadKey {
    pub link: LinkSerial,
    pub request: RequestId,
}

/// One live follow: the connection it is on, the stream that carries it and
/// the session it follows. A newer follow of the same session is on another
/// stream, so a cancel or a late event of the one it replaced never reaches it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FollowKey {
    pub link: LinkSerial,
    pub stream_id: u64,
    pub session: SessionRef,
}

/// The source behind the daemon link.
pub trait ScriptedSource: Send + 'static {
    fn start_options_on(
        &mut self,
        _read: ReadKey,
        _arguments: &agentstudio_link_wire::RouterCallArguments,
        _ticket: Option<&WorkspaceTicketBytes>,
    ) -> SourcePage {
        SourcePage::ending(PageEnd::Refused {
            reason: agentstudio_link_wire::PageRefusalReason::NotAdmitted,
        })
    }
    fn link_version(&mut self, _link: LinkSerial, _version: agentstudio_link_wire::WireVersion) {}
    /// Starts (and here completes) one Router read for a page-kind request.
    fn read_page(&mut self, request: &PageRequest) -> SourcePage;
    /// The read behind a stopped stream is cancelled.
    fn cancel_read(&mut self, request: RequestId);
    /// The events after `after` a follow starts with.
    fn follow_from(&mut self, session: &SessionRef, after: EventNumber) -> Vec<SourceEvent>;
    fn follow_binding(&self, session: &SessionRef) -> WorkspaceBinding {
        WorkspaceBinding::Ready(self.session_workspace(session))
    }
    /// The workspace a session belongs to, which a ticket must grant before
    /// any read of it; `None` admits no read when the daemon checks tickets.
    fn session_workspace(&self, _session: &SessionRef) -> Option<WorkspaceId> {
        None
    }
    /// A page read the daemon admitted, with the workspace ticket that
    /// admitted it (`None` when the daemon checks no tickets). A Router that
    /// verifies the ticket again itself (R2) overrides this; by default the
    /// source answers as `read_page`.
    fn read_page_admitted(
        &mut self,
        request: &PageRequest,
        _ticket: Option<&WorkspaceTicketBytes>,
    ) -> SourcePage {
        self.read_page(request)
    }
    /// As `read_page_admitted`, for the start of a follow.
    fn follow_from_admitted(
        &mut self,
        session: &SessionRef,
        after: EventNumber,
        _ticket: Option<&WorkspaceTicketBytes>,
    ) -> Vec<SourceEvent> {
        self.follow_from(session, after)
    }
    /// As `read_page_admitted`, naming the connection the read is on.
    fn read_page_on(
        &mut self,
        read: ReadKey,
        request: &PageRequest,
        ticket: Option<&WorkspaceTicketBytes>,
    ) -> SourcePage {
        let _ = read;
        self.read_page_admitted(request, ticket)
    }
    /// The read was stopped: its stream was cancelled or cut, or its
    /// connection closed.
    fn cancel_read_on(&mut self, read: ReadKey) {
        self.cancel_read(read.request);
    }
    /// As `follow_from_admitted`, naming the connection the follow is on.
    fn follow_from_on(
        &mut self,
        follow: &FollowKey,
        after: EventNumber,
        ticket: Option<&WorkspaceTicketBytes>,
    ) -> Vec<SourceEvent> {
        self.follow_from_admitted(&follow.session, after, ticket)
    }
    /// Pass the exact workspace captured at admission, even if the live directory
    /// has moved on by the time the Router starts the follow.
    fn follow_in_workspace(
        &mut self,
        follow: &FollowKey,
        after: EventNumber,
        ticket: Option<&WorkspaceTicketBytes>,
        _admitted: Option<WorkspaceId>,
    ) -> Vec<SourceEvent> {
        self.follow_from_on(follow, after, ticket)
    }
    /// The follow was stopped by the link: its stream was stopped, cut or
    /// replaced, or its connection closed. A follow the source ended itself
    /// is not reported back.
    fn cancel_follow_on(&mut self, _follow: &FollowKey) {}
    /// The connection `link` closed, after every cancel it was owed: the
    /// source lets go of anything it kept for that connection.
    fn connection_closed_on(&mut self, _link: LinkSerial) {}
    /// One command call the daemon admitted (M4), with the workspace ticket
    /// that admitted it. Made at most once: nothing on the link ever sends
    /// it again (R42). A source with no Router behind it cannot reach one.
    fn call_command_on(
        &mut self,
        _command: CommandKey,
        _call: &CommandCall,
        _ticket: Option<&WorkspaceTicketBytes>,
    ) -> CommandAnswer {
        CommandAnswer::Now(CommandWireOutcome::Unavailable)
    }
    /// One piece of an open stage the daemon admitted (R50), as
    /// `call_command_on`.
    fn append_stage_piece_on(
        &mut self,
        _command: CommandKey,
        _piece: &CommandPiece,
        _ticket: Option<&WorkspaceTicketBytes>,
    ) -> CommandAnswer {
        CommandAnswer::Now(CommandWireOutcome::Unavailable)
    }
}

/// One page as the source answers it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourcePage {
    pub items: Vec<RouterFrame>,
    pub end: PageEnd,
    /// The source writes nothing for this page now. The stream's bytes come
    /// later: a whole answer with `DaemonCommand::AnswerPage`, or (V8's
    /// exact-size and framing cases) raw bytes with
    /// `DaemonCommand::RawPageBytes`.
    pub raw_bytes_follow: bool,
}

impl SourcePage {
    pub fn whole(items: Vec<RouterFrame>, as_of: u64) -> Self {
        let item_count = u32::try_from(items.len()).unwrap_or(u32::MAX);
        Self {
            items,
            end: PageEnd::Whole { as_of, item_count },
            raw_bytes_follow: false,
        }
    }

    pub fn ending(end: PageEnd) -> Self {
        Self {
            items: Vec::new(),
            end,
            raw_bytes_follow: false,
        }
    }

    /// Nothing now: the source answers with `DaemonCommand::AnswerPage`.
    pub fn answered_later() -> Self {
        Self {
            items: Vec::new(),
            end: PageEnd::Cancelled,
            raw_bytes_follow: true,
        }
    }
}

/// One live event as the source writes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceEvent {
    pub event: EventNumber,
    pub frame: RouterFrame,
}

/// A read or follow the link stopped, owed to the source as a cancel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum UpstreamCancel {
    Read(ReadKey),
    Follow(FollowKey),
}

impl UpstreamCancel {
    pub(crate) fn deliver(self, source: &mut dyn ScriptedSource) {
        match self {
            Self::Read(read) => source.cancel_read_on(read),
            Self::Follow(follow) => source.cancel_follow_on(&follow),
        }
    }
}
