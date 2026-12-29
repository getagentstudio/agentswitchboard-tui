//! What the shim (or a test harness standing in for it) and the gateway link
//! say to each other: the commands the shim sends and the outputs the link
//! hands back on the queue to the screen. Kept apart from `gateway_link` so
//! the output queue can carry outputs without depending on the link itself.

use crate::{FollowEffect, PageAskRefusal, PeerIdentityNotCurrent, WitnessAnswer};
use agentstudio_link_wire::{
    CheckedPage, CommandCall, CommandPiece, CommandReply, ConnectionNumber, ControlRefusal,
    EventNumber, FollowEnd, FramingError, PageEnd, PageRequest, RequestId, RouterFrame,
    ScreenFocus, SessionRef, StreamRefusal, TicketRefusalReason, WorkspaceTicketBytes,
};

use crate::handshake_proof::{HandshakeProof, PresentationRefusal};

/// What the shim (or a test harness standing in for it) asks of the link.
#[derive(Clone, Debug)]
pub enum GatewayCommand {
    RequestStartOptions {
        request_id: RequestId,
        arguments: agentstudio_link_wire::RouterCallArguments,
    },
    RequestPage(PageRequest),
    CancelPage(RequestId),
    /// Open the live follow for a session after a witnessed baseline.
    OpenFollow {
        session: SessionRef,
        after: EventNumber,
        focus: ScreenFocus,
    },
    /// The screen stopped watching: the live follow, if any, lets go of its stream now, so
    /// the daemon stops its upstream follow (R6). Nothing more from it is shown.
    CloseFollow,
    Switch(ScreenFocus),
    /// The screen's consumer stops reading this page (a stalled reader).
    PausePageReading(RequestId),
    /// Room returns locally for this page.
    ResumePageReading(RequestId),
    PauseFollowReading,
    ResumeFollowReading,
    Witness(WitnessAnswer),
    ReportLost,
    BaselineWitnessed {
        history: u64,
        cut: EventNumber,
    },
    /// The gateway has decided the current connection is lost (silence or
    /// blackout); nothing more from it is shown.
    AbandonConnection,
    /// Present a refreshed workspace ticket on the current connection.
    /// Reads already admitted keep the grant they were admitted under.
    RefreshWorkspaceTicket(WorkspaceTicketBytes),
    /// Send one command call up on its own command stream, on `connection`
    /// only (M4). Sent at most once: a send for a connection that is not the
    /// current one admitting reads is never made, and nothing is sent again
    /// on a later connection (R42).
    SendCommandCall {
        connection: ConnectionNumber,
        call: CommandCall,
    },
    /// As `SendCommandCall`, for one piece of an open stage (R50).
    SendCommandPiece {
        connection: ConnectionNumber,
        piece: CommandPiece,
    },
    /// The shim waits no longer for this call on `connection` (its command
    /// ended another way, say by a status answer): a send still waiting is
    /// never made, and an open stream lets go now, freeing its slot. The
    /// daemon is not called back and nothing is sent again (R42); nothing
    /// more of the call is handed on, a late reply included.
    RetireCommandCall {
        connection: ConnectionNumber,
        request: RequestId,
    },
}

/// Why a command call or piece has no reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandStreamFailure {
    /// Never sent: the connection it named is not the current one admitting
    /// reads, or the link already holds the most sends. Nothing left.
    NotSent,
    /// Refused at its stream's header: the call never reached the daemon.
    Refused(StreamRefusal),
    /// The stream ended with no reply (reset, finished early, or a frame
    /// that failed its check): the call may have reached the daemon.
    Cut,
}

/// What the link hands back to the shim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GatewayOutput {
    HelloAccepted {
        connection: ConnectionNumber,
    },
    ControlRefused(ControlRefusal),
    /// A whole, checked page; at most once per request (with the fence).
    PagePublished {
        request: RequestId,
        connection: ConnectionNumber,
        page: CheckedPage,
    },
    PageEnded {
        request: RequestId,
        end: PageEnd,
    },
    /// The gateway did not take this ask, for the reason named (R17):
    /// `GATEWAY_PAGE_ASKS_IN_FLIGHT` asks are already in flight, or the
    /// number is at or below the replay floor. Nothing was asked of the
    /// daemon and no ending will follow.
    PageAskRefused {
        request: RequestId,
        reason: PageAskRefusal,
    },
    LiveEvent {
        event: EventNumber,
        frame: RouterFrame,
    },
    /// An unsaved piece of live text, after the events before it and before
    /// the ones after it; it is not a position (R7, R24).
    LivePiece {
        frame: RouterFrame,
    },
    /// The follow's named ending as it arrived on the current connection,
    /// before the follow machine acts on it.
    FollowEnded(FollowEnd),
    Follow(FollowEffect),
    ConnectionLost {
        connection: ConnectionNumber,
    },
    FrameRefused(FramingError),
    /// The far end of an introduced connection proved the pinned ML-DSA-65
    /// key and passed the presentation gate, before anything was sent.
    PeerProved {
        connection: ConnectionNumber,
        proof: HandshakeProof,
    },
    /// The presentation gate refused the connection; nothing was sent.
    IntroductionRefused {
        connection: ConnectionNumber,
        refusal: PresentationRefusal,
    },
    WorkspaceTicketAccepted {
        connection: ConnectionNumber,
        grant_generation: u64,
    },
    WorkspaceTicketRefused {
        connection: ConnectionNumber,
        reason: TicketRefusalReason,
    },
    /// The connection's pinned identity stopped being current: it is cut,
    /// nothing more from it is shown, and it closes.
    PeerIdentityNotCurrent {
        connection: ConnectionNumber,
        reason: PeerIdentityNotCurrent,
    },
    /// A command call's or piece's one reply, from the connection it was
    /// sent on (M4).
    CommandReply {
        connection: ConnectionNumber,
        reply: CommandReply,
    },
    /// A command call or piece that has no reply, and why.
    CommandStreamFailed {
        connection: ConnectionNumber,
        request: RequestId,
        failure: CommandStreamFailure,
    },
}
