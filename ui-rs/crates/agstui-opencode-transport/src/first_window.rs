//! The session's oldest messages, held apart from the window that follows the live tail.
use agentstudio_gateway_contract::observation_records::SessionObservation;
use agstui_projection::{ObservationDelta, SessionProjection};

/// The session's oldest messages, apart from the window that follows the live tail.
pub(crate) struct FirstWindow {
    pub open_id: u64,
    pub messages: SessionProjection,
}

impl FirstWindow {
    pub(crate) fn apply(&mut self, observation: SessionObservation) -> Option<ObservationDelta> {
        self.messages
            .apply_observation(self.open_id, observation)
            .ok()
    }
}

/// A walk toward the first message. It exists only while one of its reads is on its way.
pub(crate) struct FirstPageWalk {
    pub window: FirstWindow,
    pub limit: usize,
    pub fresh_cut_taken: bool,
}
