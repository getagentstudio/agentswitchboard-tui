//! Every request's named ending (R17, `GW R17:328–341`), kept apart from
//! framing errors and from a lost connection.

/// Exactly one of these ends a page, search or inspect request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageEnd {
    /// The whole page arrived; `as_of` is the event number the page is as of.
    Whole {
        as_of: EventNumberAsOf,
        item_count: u32,
    },
    /// The far end refused the request, with the reason.
    Refused { reason: PageRefusalReason },
    /// The number the page is as of can no longer be read.
    Expired,
    /// The request was cancelled.
    Cancelled,
    /// The request failed, with the reason.
    Failed { reason: PageFailureReason },
    /// A router call answered (gw/DEL-02): its items came before as page
    /// items, and the Router's reply without them is this ending.
    Answered {
        item_count: u32,
        reply: Box<RouterReply>,
    },
}

/// The Router's reply to a router call without its items, as bytes the link
/// never opens: present, and at most one Router frame.
#[derive(Clone, PartialEq, Eq)]
pub struct RouterReply(Vec<u8>);

impl RouterReply {
    /// Wraps the reply, refusing an empty one or one over the frame limit.
    pub fn new(bytes: Vec<u8>) -> Option<Self> {
        (!bytes.is_empty() && bytes.len() <= crate::wire_limits::MAX_ROUTER_FRAME_BYTES)
            .then_some(Self(bytes))
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Always false: an empty reply is never made.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Debug for RouterReply {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "RouterReply({} bytes)", self.0.len())
    }
}

/// The event number a whole page is as of (its cut).
pub type EventNumberAsOf = u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageRefusalReason {
    /// The caller is not admitted; nothing about the session is said.
    NotAdmitted,
    /// The request names a session the far end does not hold.
    UnknownSession,
    /// The request is malformed for its kind.
    BadRequest,
    /// No workspace ticket has been accepted on this connection yet.
    TicketRequired,
    /// The daemon's own identity generation is no longer current.
    IdentityNotCurrent,
}

/// Why the daemon refused a `PresentWorkspaceTicket` (pq-cryptography R4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TicketRefusalReason {
    /// The ticket failed its canonical decoding or structure.
    Malformed,
    /// The ML-DSA-65 signature did not verify.
    InvalidSignature,
    /// The ticket's time window has passed or is not valid.
    Expired,
    /// The signing key was removed, or a fence moved past the ticket.
    RevokedOrStaleFence,
    /// The ticket names another organization, machine or person.
    WrongTarget,
    /// The daemon's own identity generation is no longer current.
    IdentityNotCurrent,
    /// A refresh names another person, organization or machine than the
    /// grant it would replace.
    RefreshIdentityMismatch,
    /// The daemon holds no current authority feed to check against.
    AuthorityUnavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageFailureReason {
    /// The daemon could not reach the Router.
    RouterUnreachable,
    /// No progress within the page time limit.
    NoProgress,
    /// The request's deadline passed across attempts.
    DeadlinePassed,
    /// A frame failed its check.
    BadFrame,
}

/// How a live follow ends, as the session stream says. A lost connection is
/// never one of these: a follow stream that closes with no ending is a lost
/// connection, which the connection machine owns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FollowEnd {
    /// The Router cut the follow off (it fell behind); continue after the
    /// last witnessed position.
    Continue,
    /// The position can no longer be read; start the view again.
    StartAgain,
    /// The follow is over.
    Stop,
    /// The reader is no longer admitted (a pushed revocation, R54): the
    /// follow is over and says why, apart from an ordinary stop.
    NotAdmitted,
}

/// Refusals sent on the control stream before any request is taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlRefusal {
    /// The other side does not serve this wire version.
    UnsupportedVersion { offered: u16, served: u16 },
}

/// Refusals of a whole stream at its opening header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamRefusal {
    /// Every upward command slot is taken (`UPWARD_STREAM_SLOTS`): the
    /// command on this stream never reached the daemon (M4; the code M3 sent
    /// for every command stream).
    CommandStreamsFull,
    /// The stream names an application this link does not carry.
    UnknownApplication,
    /// The stream opened before the control hello was accepted.
    BeforeHello,
    /// A page or follow stream opened before a workspace ticket was accepted
    /// on this connection; refused at once, never queued.
    TicketRequired,
    /// The daemon's own identity generation is no longer current.
    IdentityNotCurrent,
}
