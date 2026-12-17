//! The daemon link taking the screen's switch (R10, D14): the offer machine
//! follows the newest switch, and every stream already open is given the
//! quiche urgency of its new rank, so the session now on the screen goes
//! ahead of the rest of a page it was sending for the old one. A child of
//! `daemon_link`, so it works on the link's own state.

use agentstudio_link_wire::{OfferClass, ScreenFocus, SessionRef, StreamKind};

use super::DaemonLink;
use crate::link_transport::LinkTransport;

impl DaemonLink {
    /// Applies a switch from a switch message or a request naming the screen.
    /// A late or repeated switch changes nothing. A newer one restarts the
    /// record of history writes the switch's order is read from, and re-ranks
    /// the open streams, unless the build ranks each stream once at open.
    pub(super) fn apply_focus(&mut self, focus: &ScreenFocus, transport: &mut dyn LinkTransport) {
        let newer = self.offers.apply_focus(focus);
        self.stats.applied_switch = self.offers.applied().map(|applied| applied.switch_number.0);
        if !newer {
            return;
        }
        self.stats.offered_order.clear();
        self.stats.history_writes_unrecorded = 0;
        if self.controls.rank_streams_once_at_open {
            // V9's wrong build: a stream keeps the urgency it opened with.
            return;
        }
        self.rerank_open_streams(transport);
    }

    /// Gives each open page and follow stream the urgency of its rank under
    /// the switch now applied.
    fn rerank_open_streams(&self, transport: &mut dyn LinkTransport) {
        let on_screen = |session: &SessionRef| {
            self.offers
                .applied()
                .is_some_and(|applied| &applied.session == session)
        };
        let pages = self
            .page_sessions
            .iter()
            .filter(|(stream_id, _)| self.offers.has_lane(**stream_id))
            .map(|(stream_id, session)| (*stream_id, StreamKind::Page, session));
        let follows = self
            .follow_lanes
            .iter()
            .map(|(session, (stream_id, _))| (*stream_id, StreamKind::LiveFollow, session));
        for (stream_id, kind, session) in pages.chain(follows) {
            transport.set_urgency(
                stream_id,
                OfferClass::for_stream(kind, on_screen(session)).quiche_urgency(),
            );
        }
    }
}

#[cfg(test)]
#[path = "daemon_link_focus_test.rs"]
mod tests;
