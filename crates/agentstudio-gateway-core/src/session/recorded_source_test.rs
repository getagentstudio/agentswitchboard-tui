use super::session_source::{
    ObservationStream, SessionSource, SessionSourceError, SourcePageOutcome, SourcePageRequest,
    SourceReadError,
};
use agentstudio_gateway_contract::{
    observation_records::{Cursor, OrderedRecord, RawRouterItem, TranscriptEvent},
    session_contract::{
        EndpointRef, InspectArguments, InspectResult, ObserveArguments, SessionRef,
    },
};
use std::sync::Mutex;
use tokio_util::sync::CancellationToken;
pub(crate) fn fixture_target() -> SessionRef {
    SessionRef {
        endpoint: EndpointRef {
            service_id: "00000000-0000-4000-8000-000000000001".into(),
            endpoint_id: "claude-local".into(),
        },
        session_id: "ses_fixture".into(),
    }
}
pub(crate) struct FixtureSessionSource(Mutex<(Cursor, Vec<OrderedRecord>, u64)>);
impl FixtureSessionSource {
    pub(crate) fn from_records(epoch: u64, records: Vec<OrderedRecord>) -> Self {
        let sequence = records.last().map_or(0, |r| r.sequence);
        Self(Mutex::new((Cursor { epoch, sequence }, records, 0)))
    }
    pub(crate) fn read_counts(&self) -> (u64, u64) {
        (self.0.lock().unwrap().2, 0)
    }
    pub(crate) fn append_session_item(
        &self,
        step: u64,
        raw: Box<serde_json::value::RawValue>,
    ) -> Result<Cursor, SessionSourceError> {
        let mut state = self.0.lock().map_err(|_| SessionSourceError::Unavailable)?;
        state.0.sequence += step.max(1);
        let cursor = state.0;
        state.1.push(OrderedRecord {
            sequence: cursor.sequence,
            event: TranscriptEvent::SessionItem {
                item: RawRouterItem::from_raw(raw),
            },
        });
        Ok(cursor)
    }
}
impl SessionSource for FixtureSessionSource {
    async fn inspect(&self, _: InspectArguments) -> Result<InspectResult, SessionSourceError> {
        Err(SessionSourceError::Unavailable)
    }
    async fn observe(
        &self,
        _: ObserveArguments,
        _: CancellationToken,
    ) -> Result<ObservationStream, SessionSourceError> {
        Err(SessionSourceError::Unavailable)
    }
    async fn read_page(
        &self,
        request: SourcePageRequest,
        cancellation: CancellationToken,
    ) -> Result<SourcePageOutcome, SourceReadError> {
        if cancellation.is_cancelled() {
            return Err(SourceReadError::Cancelled);
        }
        if request.target != fixture_target() {
            return Err(SessionSourceError::Denied.into());
        }
        let mut state = self.0.lock().map_err(|_| SessionSourceError::Unavailable)?;
        state.2 += 1;
        Ok(super::recorded_pages::page_outcome(
            state.0, &state.1, &request,
        ))
    }
}
