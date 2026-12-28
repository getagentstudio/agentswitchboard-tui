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
    fixture_history::{items_as_of, messages_newest_first, searchable_text, snippet_around},
    fixture_pages::{history_id, page_outcome, router_run_id},
    fixture_script::{FixtureFile, ReadTiming},
};
use crate::session::session_source::{
    DrivingCall, ObservationStream, SessionSource, SessionSourceError, SourcePageOutcome,
    SourcePageRequest, SourceReadError, SourceSearchRequest, SourceSearchResult,
};
use agentstudio_gateway_contract::session_command_wire::SessionCommandResult;
use agentstudio_gateway_contract::{
    observation_records::{
        Cursor, EndReason, GapReason, OrderedRecord, RawRouterItem, ResultReason,
        SessionObservation, TranscriptEvent, TranscriptItem, TranscriptItemKind,
    },
    session_contract::{
        EndpointRef, HistoryAvailability, InspectArguments, InspectResult, ObserveArguments,
        SessionReadiness, SessionRef,
    },
    session_read_wire::{DecimalPosition, SearchHit, SearchHitRef, SessionPosition},
};
use fixture_driving::{FixtureCommands, FixtureDrivingState};
use serde_json::value::RawValue;

pub const FIXTURE_SESSION_ID: &str = "ses_fixture";
pub const FIXTURE_SERVICE_ID: &str = "00000000-0000-4000-8000-000000000001";
pub const FIXTURE_ENDPOINT_ID: &str = "claude-local";
const OBSERVE_HISTORY_LIMIT: usize = 64;
const RECORDED_TURNS_JSON: &str = include_str!(
    "../../../agentstudio-gateway-contract/contract/router-read-contract/recorded-turns.json"
);

pub struct FixtureSessionSource {
    pub(super) client_scenario: super::fixture_script::ClientScenario,
    /// The fixture endpoint's session this source holds: `ses_fixture`, or a fork's child.
    session_id: String,
    state: Mutex<FixtureState>,
    live: broadcast::Sender<FixtureUpdate>,
    router_offline: std::sync::atomic::AtomicBool,
    next_subscription: AtomicU64,
    holds: Option<ReadHolds>,
    scripted_approvals: crate::approvals::fixture_approval_source::FixtureApprovalSource,
    live_script: Mutex<VecDeque<Vec<Box<RawValue>>>>,
    reads_started: AtomicU64,
    reads_cancelled: Arc<AtomicU64>,
    /// The driving tools' answers, by command id (`fixture_driving`).
    commands: FixtureCommands,
    /// The waiting list and the sessions forks made (`fixture_driving`).
    driving: FixtureDrivingState,
}

struct FixtureState {
    cursor: Cursor,
    retained: Vec<OrderedRecord>,
}

/// How long reads are held, against the one clock the caller passed down.
#[derive(Clone)]
struct ReadHolds {
    timing: ReadTiming,
    clock: std::sync::Arc<dyn agentstudio_link_core::LinkClock>,
}

#[derive(Clone)]
enum FixtureUpdate {
    Item {
        cursor: Cursor,
        record: OrderedRecord,
    },
    EpochReset,
    LinkLost,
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
    pub fn listed_target(&self) -> SessionRef {
        let mut target = fixture_target();
        if self.client_scenario == super::fixture_script::ClientScenario::CodexNoLog {
            target.endpoint.endpoint_id = "codex-local".into();
        }
        target
    }

    pub fn recorded_turns() -> Result<Self, SessionSourceError> {
        Ok(Self::parse_fixture_file(RECORDED_TURNS_JSON)?.0)
    }

    /// A fixture file's turns, live script and read timing; its holds run on `clock`.
    pub fn from_recorded_turns_json(
        raw_json: &str,
        clock: std::sync::Arc<dyn agentstudio_link_core::LinkClock>,
    ) -> Result<Self, SessionSourceError> {
        let (source, timing) = Self::parse_fixture_file(raw_json)?;
        Ok(source.with_timing(timing, clock))
    }

    fn parse_fixture_file(raw_json: &str) -> Result<(Self, ReadTiming), SessionSourceError> {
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
        source.client_scenario = parsed.client_scenario;
        source.live_script = Mutex::new(parsed.live_script.into());
        Ok((source, parsed.timing))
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
            client_scenario: Default::default(),
            session_id: FIXTURE_SESSION_ID.into(),
            state: Mutex::new(FixtureState {
                cursor: Cursor {
                    epoch,
                    sequence: last_sequence,
                },
                retained,
            }),
            live: broadcast::channel(256).0,
            router_offline: Default::default(),
            next_subscription: AtomicU64::new(1),
            holds: None,
            scripted_approvals:
                crate::approvals::fixture_approval_source::FixtureApprovalSource::empty(
                    fixture_target(),
                ),
            live_script: Mutex::new(VecDeque::new()),
            reads_started: AtomicU64::new(0),
            reads_cancelled: Arc::new(AtomicU64::new(0)),
            commands: FixtureCommands::default(),
            driving: FixtureDrivingState::default(),
        }
    }

    /// Hold every read for the given timing on `clock`; for checks that keep reads open.
    pub fn with_timing(
        mut self,
        timing: ReadTiming,
        clock: std::sync::Arc<dyn agentstudio_link_core::LinkClock>,
    ) -> Self {
        self.holds = Some(ReadHolds { timing, clock });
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
        self.append_event(
            sequence_step,
            TranscriptEvent::SessionItem {
                item: RawRouterItem::from_raw(raw_item),
            },
        )
    }
    pub fn append_notice(&self, text: String) -> Result<(), SessionSourceError> {
        self.append_message(TranscriptItemKind::Notice, &text)
            .map(|_| ())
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

    /// Hold a read for the delay its timing gives, on the source's clock, ending early with
    /// `Cancelled` when the reader cancels.
    async fn hold(
        &self,
        kind: &'static str,
        delay: impl FnOnce(&ReadTiming) -> Duration,
        cancellation: &CancellationToken,
    ) -> Result<HeldRead, SourceReadError> {
        let id = self.reads_started.fetch_add(1, Ordering::SeqCst) + 1;
        let held = HeldRead {
            id,
            kind,
            answered: false,
            cancelled: self.reads_cancelled.clone(),
        };
        if let Some(holds) = &self.holds {
            let delay = delay(&holds.timing);
            if !delay.is_zero() {
                tokio::select! {
                    () = cancellation.cancelled() => return Err(SourceReadError::Cancelled),
                    () = agentstudio_gateway_core::ports::runtime_clock::sleep_for(holds.clock.as_ref(),delay) => {}
                }
            }
        }
        if cancellation.is_cancelled() {
            return Err(SourceReadError::Cancelled);
        }
        Ok(held)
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

impl SessionSource for FixtureSessionSource {
    async fn local_activity(
        &self,
        target: SessionRef,
        _: CancellationToken,
    ) -> agentstudio_gateway_contract::session_activity::Activity {
        self.fixture_activity(&target).await
    }
    async fn inspect(
        &self,
        request: InspectArguments,
    ) -> Result<InspectResult, SessionSourceError> {
        let this = self.session_named(&request.target)?;
        let (cursor, _) = this.snapshot()?;
        eprintln!("fixture-inspect session={}", this.session_id);
        Ok(InspectResult {
            target: request.target,
            readiness: SessionReadiness::Live {
                history_id: history_id(cursor.epoch),
                saved_head: DecimalPosition(cursor.sequence),
                router_run_id: router_run_id(cursor.epoch),
            },
            history: HistoryAvailability::Available,
        })
    }

    async fn observe(
        &self,
        request: ObserveArguments,
        cancellation: CancellationToken,
    ) -> Result<ObservationStream, SessionSourceError> {
        let this = self.session_named(&request.target)?;
        #[cfg(any(test, feature = "fixture-gateway"))]
        if this.closed() {
            return Err(SessionSourceError::Unavailable);
        }
        if this
            .router_offline
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return Err(SessionSourceError::RouterUnreachable);
        }
        let clock = this
            .holds
            .as_ref()
            .map_or_else(crate::desktop_clock::process_clock, |holds| {
                holds.clock.clone()
            });
        let at = request
            .timeout_seconds
            .checked_mul(1_000)
            .and_then(|delta| clock.now().as_millis().checked_add(delta))
            .ok_or(SessionSourceError::Unavailable)?;
        let deadline = clock.sleep_until(agentstudio_link_core::LinkInstant::from_millis(at));
        let (cursor, retained, receiver) = {
            let state = this
                .state
                .lock()
                .map_err(|_| SessionSourceError::Unavailable)?;
            let history = state.observation_cut(&request)?;
            (state.cursor, history, this.live.subscribe())
        };
        let id = this.next_subscription.fetch_add(1, Ordering::Relaxed);
        eprintln!(
            "fixture-observe-open id={id} epoch={} sequence={}",
            cursor.epoch, cursor.sequence
        );
        let subscription = FixtureSubscription {
            id,
            cancellation,
            deadline,
        };
        let stream = stream::unfold(
            (Some(subscription), receiver, retained.into_iter(), cursor),
            move |(subscription, mut receiver, mut retained, mut cursor)| async move {
                let mut subscription = subscription?;
                if subscription.cancellation.is_cancelled() {
                    return Some((
                        SessionObservation::Ended(EndReason::Cancelled),
                        (None, receiver, retained, cursor),
                    ));
                }
                if let Some((position, observation)) = retained.next() {
                    return Some((
                        observation,
                        (Some(subscription), receiver, retained, position),
                    ));
                }
                let update = tokio::select! {
                    () = subscription.cancellation.cancelled() => SessionObservation::Ended(EndReason::Cancelled),
                    () = &mut subscription.deadline => SessionObservation::Result { epoch: cursor.epoch, reason: ResultReason::DeadlineReached, records: Vec::new() },
                    received = receiver.recv() => match received {
                        Ok(FixtureUpdate::Item { cursor: next, mut record }) => {
                            // The cut and optional current queue take their own observation
                            // positions. Keep saved event numbers for converting legacy items.
                            let Some(sequence)=cursor.sequence.checked_add(1) else {
                                return Some((SessionObservation::Ended(EndReason::StartAgain),(None,receiver,retained,cursor)));
                            };
                            cursor=Cursor{epoch:next.epoch,sequence};
                            // A fixture prompt starts as a legacy record. Live readers consume
                            // the same Router item (including its stable ID and order) as paging.
                            if matches!(&record.event, TranscriptEvent::ItemStarted { item } if item.kind == TranscriptItemKind::UserMessage || item.kind == TranscriptItemKind::Notice)
                                && let Some(saved) = items_as_of(std::slice::from_ref(&record), record.sequence).pop()
                            {
                                record.event = TranscriptEvent::SessionItem { item: saved.item };
                            }
                            record.sequence=sequence;
                            SessionObservation::Live { cursor, record }
                        }
                        Ok(FixtureUpdate::LinkLost) => SessionObservation::Ended(EndReason::Lost),
                        Ok(FixtureUpdate::EpochReset) => SessionObservation::Gap { cursor, reason: GapReason::Epoch },
                        Err(broadcast::error::RecvError::Lagged(_)) => SessionObservation::Gap { cursor, reason: GapReason::Lag },
                        Err(broadcast::error::RecvError::Closed) => SessionObservation::Ended(EndReason::Closed),
                    }
                };
                let remaining =
                    matches!(update, SessionObservation::Live { .. }).then_some(subscription);
                Some((update, (remaining, receiver, retained, cursor)))
            },
        );
        Ok(Box::pin(stream))
    }

    async fn read_page(
        &self,
        request: SourcePageRequest,
        cancellation: CancellationToken,
    ) -> Result<SourcePageOutcome, SourceReadError> {
        let this = self.session_named(&request.target)?;
        if this
            .router_offline
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return Err(SessionSourceError::RouterUnreachable.into());
        }
        let held = this
            .hold("page", ReadTiming::page_delay, &cancellation)
            .await?;
        let (cursor, records) = this.snapshot()?;
        let outcome = page_outcome(cursor, &records, &request);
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
    ) -> Result<SourceSearchResult, SourceReadError> {
        let held = self
            .hold(
                "search",
                |timing| timing.search_delay(request.words.as_str()),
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
                .and_then(|index| u32::try_from(index + 1).ok())
                .unwrap_or(u32::MAX);
            hits.push(SearchHit {
                target: target.clone(),
                hit: SearchHitRef {
                    history_id: history_id(cursor.epoch),
                    item_id: saved.view.id.clone(),
                    place: DecimalPosition(saved.view.order),
                    revision: DecimalPosition(saved.revision),
                },
                matched_field: field,
                snippet: Some(snippet),
                depth_at_cut: Some(depth),
                cut: Some(SessionPosition::SavedHistory {
                    history_id: history_id(cursor.epoch),
                    event: DecimalPosition(cursor.sequence),
                }),
            });
        }
        held.answer(&format!("word_bytes={} hits={matched}", words.len()));
        Ok(SourceSearchResult {
            hits,
            truncated: matched > request.limit,
        })
    }

    fn supports_structured_staging(&self) -> bool {
        true
    }

    async fn drive(&self, call: DrivingCall) -> Result<SessionCommandResult, SessionSourceError> {
        #[cfg(any(test, feature = "fixture-gateway"))]
        self.wait_for_script(&call).await?;
        self.session_named(call.target())?.drive_fixture(call)
    }
}

struct FixtureSubscription {
    deadline: agentstudio_link_quiche::LinkSleep,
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

/// The fixture endpoint's session `session_id` names.
fn fixture_session(session_id: &str) -> SessionRef {
    SessionRef {
        session_id: session_id.into(),
        ..fixture_target()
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

#[path = "fixture_driving.rs"]
mod fixture_driving;

#[cfg(test)]
#[path = "fixture_session_source_test.rs"]
mod tests;

#[path = "scripted_events.rs"]
mod scripted_events;

#[path = "observation_cut.rs"]
mod observation_cut;
