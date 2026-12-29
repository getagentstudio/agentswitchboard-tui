use super::{
    EndReason, LiveParts, ObservationDelta, OlderEdge, RetainedWindow, SessionProjection,
    StreamEndAction,
};
impl SessionProjection {
    pub(super) fn end_stream(&mut self, reason: EndReason) -> ObservationDelta {
        self.parts = LiveParts::default();
        self.snapshot_received = false;
        if reason == EndReason::Lost && self.running_turn_id.is_some() {
            self.unobserved_turn = self.running_turn_id.take();
        }
        if reason != EndReason::Continue {
            self.running_turn_id = None;
        }
        let action = match reason {
            EndReason::Continue => StreamEndAction::ReconnectFromCursor,
            EndReason::StartAgain => {
                self.invalidate();
                self.cursor = None;
                StreamEndAction::ReloadNewest
            }
            EndReason::NotAdmitted => {
                self.title = None;
                self.waiting_prompts.clear();
                self.unreadable_waiting = None;
                self.queue_paused = None;
                self.revoked = true;
                self.newest_too_large = false;
                self.pending = None;
                self.older = OlderEdge::Exhausted;
                self.cursor = None;
                self.as_of = None;
                self.window = RetainedWindow::default();
                StreamEndAction::RevokedCleared
            }
            EndReason::Lost => {
                self.observation_lost = true;
                StreamEndAction::LinkLost
            }
            EndReason::Completed => StreamEndAction::Stopped,
            EndReason::Cancelled | EndReason::Closed | EndReason::Stop => {
                self.observation_lost = true;
                StreamEndAction::Stopped
            }
        };
        ObservationDelta::StreamEnded { reason, action }
    }
}
