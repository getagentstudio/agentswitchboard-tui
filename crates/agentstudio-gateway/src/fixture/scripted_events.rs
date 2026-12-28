//! Publish one saved batch at a time. Ordinary Router items retain their
//! raw JSON. Lifecycle events use the same mapping as the live link.
use super::{
    FixtureSessionSource, SessionRef, SessionSourceError, TranscriptEvent, fixture_target,
};
use crate::approvals::fixture_approval_source::FixtureApprovalSource;
use serde::Deserialize;
use serde_json::value::RawValue;

#[derive(Deserialize)]
struct Header<'a> {
    kind: Option<&'a str>,
    #[serde(borrow)]
    request: Option<&'a RawValue>,
}

impl FixtureSessionSource {
    pub fn scripted_approvals(&self) -> FixtureApprovalSource {
        self.scripted_approvals.clone()
    }

    pub fn approvals_changed(&self, target: &SessionRef) -> Result<(), SessionSourceError> {
        self.session_named(target)?
            .append_event(1, TranscriptEvent::ApprovalsChanged)?;
        Ok(())
    }

    fn publish_record(&self, raw: Box<RawValue>) -> Result<(), SessionSourceError> {
        let header: Header<'_> =
            serde_json::from_str(raw.get()).map_err(|_| SessionSourceError::Unavailable)?;
        match header.kind {
            None => {
                self.append_session_item(1, raw)?;
            }
            Some("raiseApproval") => {
                let request = header.request.ok_or(SessionSourceError::Unavailable)?;
                let request = serde_json::from_str(request.get())
                    .map_err(|_| SessionSourceError::Unavailable)?;
                self.scripted_approvals
                    .raise(&fixture_target(), request)
                    .ok_or(SessionSourceError::Unavailable)?;
                self.approvals_changed(&fixture_target())?;
            }
            Some("disconnectFollow") => {
                self.live
                    .send(super::FixtureUpdate::LinkLost)
                    .map_err(|_| SessionSourceError::Unavailable)?;
                eprintln!("fixture-published follow lost");
            }
            Some("finishPrompt") => self.finish_scripted_prompt()?,
            Some("turnChanged" | "approvalsChanged") => {
                let payload =
                    serde_json::from_str(raw.get()).map_err(|_| SessionSourceError::Unavailable)?;
                self.publish_signal(payload)?;
            }
            Some(_) => return Err(SessionSourceError::Unavailable),
        }
        Ok(())
    }

    /// Publish the next scripted live batch. Returns false when the script is spent.
    pub fn publish_next_scripted_batch(&self) -> Result<bool, SessionSourceError> {
        #[cfg(any(test, feature = "fixture-gateway"))]
        if self.release_side_chat() {
            return Ok(true);
        }
        if self.publish_daily_transition()? {
            return Ok(true);
        }
        let batch = self
            .live_script
            .lock()
            .map_err(|_| SessionSourceError::Unavailable)?
            .pop_front();
        let Some(batch) = batch else {
            return Ok(false);
        };
        let count = batch.len();
        for item in batch {
            self.publish_record(item)?;
        }
        eprintln!("fixture-live-batch items={count}");
        Ok(true)
    }
}
