use super::{
    FixtureFile, FixtureSessionSource, OrderedRecord, RawRouterItem, ReadTiming,
    SessionSourceError, TranscriptEvent,
};
use std::sync::Mutex;
pub(super) fn decode(
    raw_json: &str,
) -> Result<(FixtureSessionSource, ReadTiming), SessionSourceError> {
    let parsed: FixtureFile =
        serde_json::from_str(raw_json).map_err(|_| SessionSourceError::Unavailable)?;
    let retained: Vec<OrderedRecord> = parsed
        .turns
        .into_iter()
        .map(|entry| OrderedRecord {
            sequence: entry.sequence,
            event: TranscriptEvent::SessionItem {
                item: RawRouterItem::from_raw(entry.item),
            },
        })
        .collect();
    let mut source = FixtureSessionSource::from_records(1, retained);
    source.client_scenario = parsed.client_scenario;
    #[cfg(any(test, feature = "fixture-gateway"))]
    if source.client_scenario == crate::fixture::fixture_script::ClientScenario::Gate0Showcase {
        source.scripted_approvals =
            crate::approvals::fixture_approval_source::FixtureApprovalSource::seeded(
                super::fixture_target(),
            )
            .map_err(|_| SessionSourceError::Unavailable)?;
    }
    source.live_script = Mutex::new(parsed.live_script.into());
    Ok((source, parsed.timing))
}
