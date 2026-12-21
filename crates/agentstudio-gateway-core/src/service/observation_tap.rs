//! Feeds one open attachment's live items into the session's derived copy, and closes the
//! copy when the last attachment of that session ends.

use agentstudio_gateway_contract::{
    observation_records::{SessionObservation, TranscriptEvent},
    session_contract::SessionRef,
};
use futures_util::StreamExt;

use crate::session::{copy_cache::SessionCopyCache, session_source::ObservationStream};

struct Attachment {
    cache: SessionCopyCache,
    target: SessionRef,
}

impl Drop for Attachment {
    fn drop(&mut self) {
        self.cache.detach(&self.target);
    }
}

pub(super) fn tap_observation(
    observation: ObservationStream,
    cache: SessionCopyCache,
    target: SessionRef,
) -> ObservationStream {
    cache.attach(&target);
    let attachment = Attachment { cache, target };
    Box::pin(observation.inspect(move |frame| {
        if let SessionObservation::Live { cursor, record } = frame
            && let TranscriptEvent::SessionItem { item } = &record.event
        {
            attachment
                .cache
                .apply_live(&attachment.target, cursor.sequence, item);
        }
    }))
}
