//! What the daemon's source (or a harness standing in for it) tells the
//! daemon link while it runs: later page answers, live events and endings,
//! and the raw writes V6, V8 and V13 script.

use agentstudio_link_wire::{
    CommandWireOutcome, ConnectionNumber, FollowEnd, RequestId, RouterFrame, SessionRef,
};

use crate::daemon_source::{CommandKey, FollowKey, ReadKey, SourceEvent, SourcePage};

/// What the source (or a harness standing in for it) tells the daemon while
/// it runs.
#[derive(Clone, Debug)]
pub enum DaemonCommand {
    /// The ending of a command call or piece its source answered later:
    /// written on that call's stream, on that connection only. A call whose
    /// stream or connection is gone takes nothing.
    AnswerCommand {
        command: CommandKey,
        outcome: CommandWireOutcome,
    },
    /// The answer to a read its source answered later: written on that
    /// read's stream, on that connection only, as a synchronous answer is.
    AnswerPage { read: ReadKey, page: SourcePage },
    /// A live event for one connection's follow.
    LiveOn {
        follow: FollowKey,
        event: SourceEvent,
    },
    /// An unsaved piece of live text for one connection's follow.
    PieceOn {
        follow: FollowKey,
        frame: RouterFrame,
    },
    /// A complete directory withdrew this follow's workspace binding.
    BindingRevokedOn { follow: FollowKey },
    /// The session stream ends one connection's follow.
    EndFollowOn { follow: FollowKey, end: FollowEnd },
    /// A live event for a followed session.
    Live {
        session: SessionRef,
        event: SourceEvent,
    },
    /// The session stream ends the follow (continue, start again, stop).
    EndFollow { session: SessionRef, end: FollowEnd },
    /// Write a raw frame body on a page stream (V8 exact-size and framing
    /// cases); the stream is finished only if `fin`.
    RawPageBytes {
        request: RequestId,
        bytes: Vec<u8>,
        fin: bool,
    },
    /// As `RawPageBytes`, acted on only by the side serving `connection`
    /// (V13: one connection's late completion, written after another
    /// connection's answer was shown).
    RawPageBytesOnConnection {
        connection: ConnectionNumber,
        request: RequestId,
        bytes: Vec<u8>,
        fin: bool,
    },
    /// Abandon a page stream's write half (a reset, so no clean finish).
    ResetPage { request: RequestId },
    /// The session stream loses one piece before the link: the next live
    /// event's frame count does not continue from the last (V6's live piece
    /// that does not continue from the text held).
    SkipLiveFrame { session: SessionRef },
    /// A live event that names an older connection, delivered on this one's
    /// follow stream (V6: data from the old connection arriving after the
    /// new one is in use). Its frame count is the lane's next, so only the
    /// connection it names tells it apart.
    LateLiveFromConnection {
        session: SessionRef,
        connection: ConnectionNumber,
        event: SourceEvent,
    },
    /// Ends the session's follow with an ending frame that names
    /// `connection`, then finishes the stream. Naming an older connection
    /// leaves the stream with no ending the gateway can accept (V6).
    FollowEndNamingConnection {
        session: SessionRef,
        connection: ConnectionNumber,
        end: FollowEnd,
    },
}
