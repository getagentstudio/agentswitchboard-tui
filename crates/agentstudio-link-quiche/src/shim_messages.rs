//! What the shim (or a test harness standing in for it) and the gateway link
//! say to each other: the commands the shim sends and the outputs the link
//! hands back on the queue to the screen. Kept apart from `gateway_link` so
//! the output queue can carry outputs without depending on the link itself.

use agentstudio_link_core::{FollowEffect, PageAskRefusal, WitnessAnswer};
use agentstudio_link_wire::{
    CheckedPage, ConnectionNumber, ControlRefusal, EventNumber, FollowEnd, FramingError, PageEnd,
    PageRequest, RequestId, RouterFrame, ScreenFocus, SessionRef,
};

/// What the shim (or a test harness standing in for it) asks of the link.
#[derive(Clone, Debug)]
pub enum GatewayCommand {
    RequestPage(PageRequest),
    CancelPage(RequestId),
    /// Open the live follow for a session after a witnessed baseline.
    OpenFollow {
        session: SessionRef,
        after: EventNumber,
        focus: ScreenFocus,
    },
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
    /// The follow's named ending as it arrived on the current connection,
    /// before the follow machine acts on it.
    FollowEnded(FollowEnd),
    Follow(FollowEffect),
    ConnectionLost {
        connection: ConnectionNumber,
    },
    FrameRefused(FramingError),
}
