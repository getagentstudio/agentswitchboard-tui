//! What one step of the page machine (M7) hands the gateway: its effects,
//! why an ask or a read was refused, how an ask for a number is classified,
//! and the stream a step names.

use agentstudio_link_wire::{CheckedPage, ConnectionNumber, PageEnd, RequestId};

/// One stream on one connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StreamRef {
    pub connection: ConnectionNumber,
    pub stream_id: u64,
}

/// What the gateway does after one step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageEffect {
    /// Hand this whole page on to the shim. Emitted at most once a request.
    Publish {
        request: RequestId,
        page: CheckedPage,
    },
    /// Shut this stream for reading now (frees our buffers at once).
    ShutdownRead(StreamRef),
    /// The request ended with this named ending; nothing of it is shown.
    Ended { request: RequestId, end: PageEnd },
    /// Six stopped streams are still not gone after the release time.
    ConnectionStuck,
    /// The step applied with nothing for the gateway to do.
    Accepted,
    /// The step names an unknown request or stream, or an old connection,
    /// or replays a request already ended; nothing changed and the refusal
    /// is counted. Nothing is owed the screen.
    Refused,
    /// An ask not taken, for a reason the screen is told (R17): nothing was
    /// opened, nothing is asked of the daemon, and no ending follows.
    AskRefused {
        request: RequestId,
        reason: PageAskRefusal,
    },
}

/// Why an ask was not taken, as the screen is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageAskRefusal {
    /// The gateway already holds its most asks in flight; ask again later.
    AsksInFlight,
    /// The number is at or below the floor the forgotten request numbers
    /// folded into: it may replay a request already ended, which must not
    /// be shown twice (V5). Ask again with a new number.
    BelowReplayFloor,
}

/// How an ask for a number is answered, decided before anything is opened
/// and before the gateway counts its asks in flight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AskClass {
    /// Not open, not known to have ended, above the forgotten floor: the ask
    /// opens a request.
    Fresh,
    /// Open now or known to have ended: a replay, refused silently (V5).
    Replay,
    /// At or below the forgotten floor: refused with `BelowReplayFloor`.
    AtOrBelowFloor,
}

/// Why a read could not start now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartRefusal {
    NotAsked,
    NoReadingPlace,
    NoAbandoningPlace,
    NoStreamNumber,
}
