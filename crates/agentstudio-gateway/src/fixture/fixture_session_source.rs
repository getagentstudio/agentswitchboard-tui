use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use futures_util::stream;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use crate::session::session_source::{ObservationStream, SessionSource, SessionSourceError};
use agentstudio_gateway_contract::{
    local_gateway_wire::{ReadPageArguments, ReadPageResult},
    observation_records::{
        Cursor, EndReason, GapReason, OrderedRecord, RawRouterItem, ResultReason,
        SessionObservation, TranscriptEvent, TranscriptItem, TranscriptItemKind,
    },
    session_contract::{
        EndpointRef, FixtureCapabilities, HistoryAvailability, InspectArguments, InspectResult,
        ObserveArguments, ProviderState, SessionRef,
    },
};
use serde::Deserialize;
use serde_json::value::RawValue;

pub const FIXTURE_SESSION_ID: &str = "ses_fixture";
pub const FIXTURE_SERVICE_ID: &str = "00000000-0000-4000-8000-000000000001";
pub const FIXTURE_ENDPOINT_ID: &str = "claude-local";
const MAX_STAGE1_PAGE_LIMIT: usize = 64;
const RECORDED_TURNS_JSON: &str = include_str!(
    "../../../agentstudio-gateway-contract/contract/router-read-contract/recorded-turns.json"
);

#[derive(Deserialize)]
struct RecordedTurnsFile {
    turns: Vec<RecordedTurnEntry>,
}

#[derive(Deserialize)]
struct RecordedTurnEntry {
    sequence: u64,
    item: Box<RawValue>,
}

pub struct FixtureSessionSource {
    state: Mutex<FixtureState>,
    live: broadcast::Sender<FixtureUpdate>,
    next_subscription: AtomicU64,
}

struct FixtureState {
    cursor: Cursor,
    retained: Vec<OrderedRecord>,
}

#[derive(Clone)]
enum FixtureUpdate {
    Item {
        cursor: Cursor,
        record: OrderedRecord,
    },
    EpochReset,
}

impl Default for FixtureSessionSource {
    fn default() -> Self {
        let first_sequence = 9_007_199_254_740_991;
        let retained = vec![
            record(
                first_sequence,
                "msg_fixture_initial",
                TranscriptItemKind::UserMessage,
                "Fixture history before attachment",
            ),
            record(
                first_sequence + 1,
                "msg_fixture_history",
                TranscriptItemKind::Notice,
                "Fixture history second item",
            ),
        ];
        Self {
            state: Mutex::new(FixtureState {
                cursor: Cursor {
                    epoch: 1,
                    sequence: first_sequence + 1,
                },
                retained,
            }),
            live: broadcast::channel(32).0,
            next_subscription: AtomicU64::new(1),
        }
    }
}

impl FixtureSessionSource {
    pub fn recorded_turns() -> Result<Self, SessionSourceError> {
        Self::from_recorded_turns_json(RECORDED_TURNS_JSON)
    }

    pub fn from_recorded_turns_json(raw_json: &str) -> Result<Self, SessionSourceError> {
        let parsed: RecordedTurnsFile =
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
        let last_sequence = retained.last().map_or(0, |record| record.sequence);
        Ok(Self {
            state: Mutex::new(FixtureState {
                cursor: Cursor {
                    epoch: 1,
                    sequence: last_sequence,
                },
                retained,
            }),
            live: broadcast::channel(64).0,
            next_subscription: AtomicU64::new(1),
        })
    }

    pub fn oversized_item() -> Result<Self, SessionSourceError> {
        let huge = "x".repeat(540 * 1024);
        let raw_json = format!(
            r#"{{"id":"item_oversized","turn":"t_big","order":"1","firstSeenAtMs":1700000000000,"body":{{"kind":"user","body":{{"kind":"message","sender":"","text":{{"cut":false,"text":"{huge}"}}}}}}}}"#
        );
        let raw = RawValue::from_string(raw_json).map_err(|_| SessionSourceError::Unavailable)?;
        Ok(Self::from_records(
            1,
            vec![OrderedRecord {
                sequence: 10,
                event: TranscriptEvent::SessionItem {
                    item: RawRouterItem::from_raw(raw),
                },
            }],
        ))
    }

    pub fn from_records(epoch: u64, retained: Vec<OrderedRecord>) -> Self {
        let last_sequence = retained.last().map_or(0, |record| record.sequence);
        Self {
            state: Mutex::new(FixtureState {
                cursor: Cursor {
                    epoch,
                    sequence: last_sequence,
                },
                retained,
            }),
            live: broadcast::channel(64).0,
            next_subscription: AtomicU64::new(1),
        }
    }

    pub fn append_session_item(
        &self,
        sequence_step: u64,
        raw_item: Box<RawValue>,
    ) -> Result<Cursor, SessionSourceError> {
        let step = sequence_step.max(1);
        let mut state = self
            .state
            .lock()
            .map_err(|_| SessionSourceError::Unavailable)?;
        state.cursor.sequence = state
            .cursor
            .sequence
            .checked_add(step)
            .ok_or(SessionSourceError::Unavailable)?;
        let cursor = state.cursor;
        let record = OrderedRecord {
            sequence: cursor.sequence,
            event: TranscriptEvent::SessionItem {
                item: RawRouterItem::from_raw(raw_item),
            },
        };
        state.retained.push(record.clone());
        let _ = self.live.send(FixtureUpdate::Item { cursor, record });
        eprintln!(
            "fixture-published epoch={} sequence={}",
            cursor.epoch, cursor.sequence
        );
        Ok(cursor)
    }

    pub fn append_notice(&self, text: String) -> Result<(), SessionSourceError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| SessionSourceError::Unavailable)?;
        state.cursor.sequence = state
            .cursor
            .sequence
            .checked_add(1)
            .ok_or(SessionSourceError::Unavailable)?;
        let cursor = state.cursor;
        let record = record(
            cursor.sequence,
            &format!("msg_fixture_{}_{}", cursor.epoch, cursor.sequence),
            TranscriptItemKind::Notice,
            &text,
        );
        state.retained.push(record.clone());
        let _ = self.live.send(FixtureUpdate::Item { cursor, record });
        eprintln!(
            "fixture-published epoch={} sequence={}",
            cursor.epoch, cursor.sequence
        );
        Ok(())
    }

    pub fn reset_epoch(&self) -> Result<(), SessionSourceError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| SessionSourceError::Unavailable)?;
        let epoch = state
            .cursor
            .epoch
            .checked_add(1)
            .ok_or(SessionSourceError::Unavailable)?;
        state.cursor = Cursor { epoch, sequence: 1 };
        state.retained = vec![record(
            1,
            &format!("msg_fixture_replacement_{epoch}"),
            TranscriptItemKind::UserMessage,
            "Fixture history from replacement snapshot",
        )];
        let _ = self.live.send(FixtureUpdate::EpochReset);
        Ok(())
    }
}

impl SessionSource for Arc<FixtureSessionSource> {
    async fn inspect(
        &self,
        request: InspectArguments,
    ) -> Result<InspectResult, SessionSourceError> {
        require_fixture_target(&request.target)?;
        eprintln!("fixture-inspect session={FIXTURE_SESSION_ID}");
        Ok(InspectResult {
            target: request.target,
            state: ProviderState::Idle,
            capabilities: FixtureCapabilities::default(),
            history: HistoryAvailability::Available,
        })
    }

    async fn observe(
        &self,
        request: ObserveArguments,
        cancellation: CancellationToken,
    ) -> Result<ObservationStream, SessionSourceError> {
        require_fixture_target(&request.target)?;
        let deadline = tokio::time::Instant::now()
            .checked_add(Duration::from_secs(request.timeout_seconds))
            .ok_or(SessionSourceError::Unavailable)?;
        let (cursor, retained, receiver) = {
            let state = self
                .state
                .lock()
                .map_err(|_| SessionSourceError::Unavailable)?;
            (state.cursor, state.retained.clone(), self.live.subscribe())
        };
        let id = self.next_subscription.fetch_add(1, Ordering::Relaxed);
        eprintln!(
            "fixture-observe-open id={id} epoch={} sequence={}",
            cursor.epoch, cursor.sequence
        );
        let subscription = FixtureSubscription { id, cancellation };
        let stream = stream::unfold(
            (
                Some(subscription),
                receiver,
                retained.into_iter(),
                false,
                cursor,
            ),
            move |(subscription, mut receiver, mut retained, marker_sent, mut cursor)| async move {
                let subscription = subscription?;
                if subscription.cancellation.is_cancelled() {
                    return Some((
                        SessionObservation::Ended(EndReason::Cancelled),
                        (None, receiver, retained, marker_sent, cursor),
                    ));
                }
                if let Some(record) = retained.next() {
                    let position = Cursor {
                        sequence: record.sequence,
                        ..cursor
                    };
                    return Some((
                        SessionObservation::History {
                            cursor: position,
                            record,
                        },
                        (Some(subscription), receiver, retained, false, cursor),
                    ));
                }
                if !marker_sent {
                    return Some((
                        SessionObservation::SnapshotEnd(cursor),
                        (Some(subscription), receiver, retained, true, cursor),
                    ));
                }
                let update = tokio::select! {
                    () = subscription.cancellation.cancelled() => SessionObservation::Ended(EndReason::Cancelled),
                    () = tokio::time::sleep_until(deadline) => SessionObservation::Result { epoch: cursor.epoch, reason: ResultReason::DeadlineReached, records: Vec::new() },
                    received = receiver.recv() => match received {
                        Ok(FixtureUpdate::Item { cursor: next, record }) => {
                            cursor = next;
                            SessionObservation::Live { cursor: next, record }
                        }
                        Ok(FixtureUpdate::EpochReset) => SessionObservation::Gap { cursor, reason: GapReason::Epoch },
                        Err(broadcast::error::RecvError::Lagged(_)) => SessionObservation::Gap { cursor, reason: GapReason::Lag },
                        Err(broadcast::error::RecvError::Closed) => SessionObservation::Ended(EndReason::Closed),
                    }
                };
                let remaining =
                    matches!(update, SessionObservation::Live { .. }).then_some(subscription);
                Some((update, (remaining, receiver, retained, true, cursor)))
            },
        );
        Ok(Box::pin(stream))
    }

    async fn read_page(
        &self,
        request: ReadPageArguments,
    ) -> Result<ReadPageResult, SessionSourceError> {
        require_fixture_target(&request.target)?;
        let limit = request.limit.clamp(1, MAX_STAGE1_PAGE_LIMIT);
        let (epoch, as_of_sequence, matching) = {
            let state = self
                .state
                .lock()
                .map_err(|_| SessionSourceError::Unavailable)?;
            let eligible: Vec<OrderedRecord> = match request.before_sequence {
                Some(before) => state
                    .retained
                    .iter()
                    .filter(|record| record.sequence < before)
                    .cloned()
                    .collect(),
                None => state.retained.clone(),
            };
            (state.cursor.epoch, state.cursor.sequence, eligible)
        };
        let total = matching.len();
        let start = total.saturating_sub(limit);
        let has_more = start > 0;
        let items = matching.into_iter().skip(start).collect::<Vec<_>>();
        let oldest_sequence = items.first().map(|record| record.sequence);
        let newest_sequence = items.last().map(|record| record.sequence);
        eprintln!(
            "fixture-read-page session={FIXTURE_SESSION_ID} before={:?} limit={limit} returned={} has_more={has_more}",
            request.before_sequence,
            items.len()
        );
        Ok(ReadPageResult {
            target: request.target,
            epoch,
            as_of_sequence,
            items,
            has_more,
            oldest_sequence,
            newest_sequence,
        })
    }
}

struct FixtureSubscription {
    id: u64,
    cancellation: CancellationToken,
}

impl Drop for FixtureSubscription {
    fn drop(&mut self) {
        eprintln!("fixture-observe-close id={}", self.id);
    }
}

pub fn fixture_target() -> SessionRef {
    SessionRef {
        endpoint: EndpointRef {
            service_id: FIXTURE_SERVICE_ID.into(),
            endpoint_id: FIXTURE_ENDPOINT_ID.into(),
        },
        session_id: FIXTURE_SESSION_ID.into(),
    }
}

fn require_fixture_target(target: &SessionRef) -> Result<(), SessionSourceError> {
    if *target == fixture_target() {
        Ok(())
    } else {
        Err(SessionSourceError::Denied)
    }
}

fn record(sequence: u64, item_id: &str, kind: TranscriptItemKind, text: &str) -> OrderedRecord {
    OrderedRecord {
        sequence,
        event: TranscriptEvent::ItemStarted {
            item: TranscriptItem {
                item_id: item_id.into(),
                kind,
                text: Some(text.into()),
            },
        },
    }
}

#[cfg(test)]
#[path = "fixture_session_source_test.rs"]
mod tests;
