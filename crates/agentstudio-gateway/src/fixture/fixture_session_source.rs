use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use futures_util::stream;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use super::{
    fixture_history::{
        SavedItem, Window, items_as_of, messages_newest_first, newest_window, searchable_text,
        snippet_around,
    },
    fixture_script::{FixtureFile, ReadTiming},
};
use crate::session::session_source::{
    ObservationStream, SessionSource, SessionSourceError, SourcePage, SourcePageOutcome,
    SourcePageRequest, SourcePageSelector, SourceSearchRequest, SourceSearchResult,
};
use agentstudio_gateway_contract::{
    observation_records::{
        Cursor, EndReason, GapReason, OrderedRecord, RawRouterItem, ResultReason,
        SessionObservation, TranscriptEvent, TranscriptItem, TranscriptItemKind,
    },
    session_contract::{
        EndpointRef, FixtureCapabilities, HistoryAvailability, InspectArguments, InspectResult,
        ObserveArguments, ProviderState, SessionRef,
    },
    session_read_wire::{
        DecimalPosition, HitMatch, PageEdge, SearchHit, SearchHitRef, SessionPosition,
        StartAgainReason,
    },
};
use serde_json::value::RawValue;

pub const FIXTURE_SESSION_ID: &str = "ses_fixture";
pub const FIXTURE_SERVICE_ID: &str = "00000000-0000-4000-8000-000000000001";
pub const FIXTURE_ENDPOINT_ID: &str = "claude-local";
/// Whole messages on each side of a hit in an `Around` page.
const AROUND_MESSAGES_EACH_SIDE: usize = 3;
const RECORDED_TURNS_JSON: &str = include_str!(
    "../../../agentstudio-gateway-contract/contract/router-read-contract/recorded-turns.json"
);

pub struct FixtureSessionSource {
    state: Mutex<FixtureState>,
    live: broadcast::Sender<FixtureUpdate>,
    next_subscription: AtomicU64,
    timing: ReadTiming,
    live_script: Mutex<VecDeque<Vec<Box<RawValue>>>>,
    reads_started: AtomicU64,
    reads_cancelled: Arc<AtomicU64>,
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
        Self::from_records(
            1,
            vec![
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
            ],
        )
    }
}

impl FixtureSessionSource {
    pub fn recorded_turns() -> Result<Self, SessionSourceError> {
        Self::from_recorded_turns_json(RECORDED_TURNS_JSON)
    }

    pub fn from_recorded_turns_json(raw_json: &str) -> Result<Self, SessionSourceError> {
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
        let mut source = Self::from_records(1, retained);
        source.timing = parsed.timing;
        source.live_script = Mutex::new(parsed.live_script.into());
        Ok(source)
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
            live: broadcast::channel(256).0,
            next_subscription: AtomicU64::new(1),
            timing: ReadTiming::default(),
            live_script: Mutex::new(VecDeque::new()),
            reads_started: AtomicU64::new(0),
            reads_cancelled: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Hold every read for the given timing; for checks that keep reads open.
    pub fn with_timing(mut self, timing: ReadTiming) -> Self {
        self.timing = timing;
        self
    }

    /// Source page reads and searches started, and those cancelled before answering.
    pub fn read_counts(&self) -> (u64, u64) {
        (
            self.reads_started.load(Ordering::SeqCst),
            self.reads_cancelled.load(Ordering::SeqCst),
        )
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

    /// Publish the next scripted live batch. Returns `false` when the script is spent.
    pub fn publish_next_scripted_batch(&self) -> Result<bool, SessionSourceError> {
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
            self.append_session_item(1, item)?;
        }
        eprintln!("fixture-live-batch items={count}");
        Ok(true)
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

    fn snapshot(&self) -> Result<(Cursor, Vec<OrderedRecord>), SessionSourceError> {
        let state = self
            .state
            .lock()
            .map_err(|_| SessionSourceError::Unavailable)?;
        Ok((state.cursor, state.retained.clone()))
    }

    /// Hold a read for `delay`, ending early with `Cancelled` when the reader cancels.
    async fn hold(
        &self,
        kind: &'static str,
        delay: Duration,
        cancellation: &CancellationToken,
    ) -> Result<HeldRead, SessionSourceError> {
        let id = self.reads_started.fetch_add(1, Ordering::SeqCst) + 1;
        let held = HeldRead {
            id,
            kind,
            answered: false,
            cancelled: self.reads_cancelled.clone(),
        };
        if !delay.is_zero() {
            tokio::select! {
                () = cancellation.cancelled() => return Err(SessionSourceError::Cancelled),
                () = tokio::time::sleep(delay) => {}
            }
        }
        if cancellation.is_cancelled() {
            return Err(SessionSourceError::Cancelled);
        }
        Ok(held)
    }

    fn page_outcome(
        cursor: Cursor,
        records: &[OrderedRecord],
        request: &SourcePageRequest,
    ) -> SourcePageOutcome {
        let history_id = history_id(cursor.epoch);
        let (as_of, before) = match &request.selector {
            SourcePageSelector::Newest => (cursor.sequence, None),
            SourcePageSelector::OlderThan { pin_id, before } => match parse_pin(pin_id) {
                Some((epoch, as_of)) if epoch == cursor.epoch && as_of <= cursor.sequence => {
                    (as_of, Some(before.0))
                }
                Some((epoch, _)) if epoch != cursor.epoch => {
                    return SourcePageOutcome::StartAgain(StartAgainReason::HistoryReplaced);
                }
                _ => return SourcePageOutcome::StartAgain(StartAgainReason::PinExpired),
            },
            SourcePageSelector::Around { hit } => {
                return Self::around(cursor, records, hit);
            }
        };
        let items = items_as_of(records, as_of);
        match newest_window(&items, before, request.item_limit, request.max_bytes) {
            Window::FirstItemTooLarge { needed_bytes } => {
                SourcePageOutcome::ItemTooLarge { needed_bytes }
            }
            Window::Items { items, older } => SourcePageOutcome::Page(SourcePage {
                pin_id: pin_id(cursor.epoch, as_of),
                as_of: SessionPosition::SavedHistory {
                    history_id,
                    event: DecimalPosition(as_of),
                },
                items: items.into_iter().map(|saved| saved.item).collect(),
                older,
                newer: PageEdge::Exhausted,
                hit: None,
            }),
        }
    }

    fn around(cursor: Cursor, records: &[OrderedRecord], hit: &SearchHitRef) -> SourcePageOutcome {
        let items = items_as_of(records, cursor.sequence);
        let found = items.iter().find(|saved| saved.view.id == hit.item_id);
        let (Some(found), true) = (found, hit.history_id == history_id(cursor.epoch)) else {
            return SourcePageOutcome::HitExpired;
        };
        let messages = messages_newest_first(&items);
        let Some(at) = messages
            .iter()
            .position(|(_, ids)| ids.contains(&found.view.id))
        else {
            return SourcePageOutcome::HitExpired;
        };
        let newest = at.saturating_sub(AROUND_MESSAGES_EACH_SIDE);
        let oldest = (at + AROUND_MESSAGES_EACH_SIDE).min(messages.len() - 1);
        let wanted: Vec<&String> = messages[newest..=oldest]
            .iter()
            .flat_map(|(_, ids)| ids)
            .collect();
        let window: Vec<&SavedItem> = items
            .iter()
            .filter(|saved| wanted.contains(&&saved.view.id))
            .collect();
        let edge = |more: bool, place: Option<u64>| match (more, place) {
            (true, Some(place)) => PageEdge::More {
                from: DecimalPosition(place),
            },
            _ => PageEdge::Exhausted,
        };
        SourcePageOutcome::Page(SourcePage {
            pin_id: pin_id(cursor.epoch, cursor.sequence),
            as_of: SessionPosition::SavedHistory {
                history_id: history_id(cursor.epoch),
                event: DecimalPosition(cursor.sequence),
            },
            older: edge(
                oldest + 1 < messages.len(),
                window.first().map(|saved| saved.view.order),
            ),
            newer: edge(newest > 0, window.last().map(|saved| saved.view.order)),
            items: window.into_iter().map(|saved| saved.item.clone()).collect(),
            hit: Some(if found.revision > hit.revision.0 {
                HitMatch::Changed
            } else {
                HitMatch::Unchanged
            }),
        })
    }
}

/// A source read in progress: counted as cancelled when dropped before it answered.
struct HeldRead {
    id: u64,
    kind: &'static str,
    answered: bool,
    cancelled: Arc<AtomicU64>,
}

impl HeldRead {
    fn answer(mut self, summary: &str) {
        self.answered = true;
        eprintln!("fixture-read-{} id={} {summary}", self.kind, self.id);
    }
}

impl Drop for HeldRead {
    fn drop(&mut self) {
        if !self.answered {
            self.cancelled.fetch_add(1, Ordering::SeqCst);
            eprintln!("fixture-read-cancelled kind={} id={}", self.kind, self.id);
        }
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
        request: SourcePageRequest,
        cancellation: CancellationToken,
    ) -> Result<SourcePageOutcome, SessionSourceError> {
        require_fixture_target(&request.target)?;
        let held = self
            .hold("page", self.timing.page_delay(), &cancellation)
            .await?;
        let (cursor, records) = self.snapshot()?;
        let outcome = FixtureSessionSource::page_outcome(cursor, &records, &request);
        let summary = match &outcome {
            SourcePageOutcome::Page(page) => format!(
                "selector={:?} limit={} returned={} older={:?}",
                request.selector,
                request.item_limit,
                page.items.len(),
                page.older
            ),
            other => format!("selector={:?} ended={other:?}", request.selector),
        };
        held.answer(&summary);
        Ok(outcome)
    }

    async fn search(
        &self,
        request: SourceSearchRequest,
        cancellation: CancellationToken,
    ) -> Result<SourceSearchResult, SessionSourceError> {
        let held = self
            .hold(
                "search",
                self.timing.search_delay(request.words.as_str()),
                &cancellation,
            )
            .await?;
        let target = fixture_target();
        if request.endpoint != target.endpoint {
            held.answer("hits=0 scope=other-endpoint");
            return Ok(SourceSearchResult {
                hits: Vec::new(),
                truncated: false,
            });
        }
        let (cursor, records) = self.snapshot()?;
        let items = items_as_of(&records, cursor.sequence);
        let messages = messages_newest_first(&items);
        let words = request.words.as_str();
        let mut hits = Vec::new();
        let mut matched = 0_u32;
        for saved in items.iter().rev() {
            let Some((field, text)) = searchable_text(&saved.item) else {
                continue;
            };
            let Some(snippet) = snippet_around(&text, words) else {
                continue;
            };
            matched += 1;
            if matched > request.limit {
                continue;
            }
            let depth = messages
                .iter()
                .position(|(_, ids)| ids.contains(&saved.view.id))
                .map_or(u32::MAX, |index| index as u32 + 1);
            hits.push(SearchHit {
                target: target.clone(),
                hit: SearchHitRef {
                    history_id: history_id(cursor.epoch),
                    item_id: saved.view.id.clone(),
                    place: DecimalPosition(saved.view.order),
                    revision: DecimalPosition(saved.revision),
                },
                matched_field: field,
                snippet,
                depth_at_cut: depth,
                cut: SessionPosition::SavedHistory {
                    history_id: history_id(cursor.epoch),
                    event: DecimalPosition(cursor.sequence),
                },
            });
        }
        held.answer(&format!("words={words:?} hits={matched}"));
        Ok(SourceSearchResult {
            hits,
            truncated: matched > request.limit,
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

fn history_id(epoch: u64) -> String {
    format!("history-{epoch}")
}

fn pin_id(epoch: u64, as_of: u64) -> String {
    format!("pin-{epoch}-{as_of}")
}

fn parse_pin(pin: &str) -> Option<(u64, u64)> {
    let (epoch, as_of) = pin.strip_prefix("pin-")?.split_once('-')?;
    Some((epoch.parse().ok()?, as_of.parse().ok()?))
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
