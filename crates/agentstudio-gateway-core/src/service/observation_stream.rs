use std::{sync::Arc, time::Duration};

use crate::ports::diagnostic_sink::{DiagnosticSink, GatewayDiagnostic};
use agentstudio_link_core::LinkClock;
use bytes::Bytes;
use futures_util::{StreamExt, stream};
#[derive(Debug, PartialEq, Eq)]
pub struct ObservationFrame {
    pub event: &'static str,
    pub json_data: String,
    pub encoded_sse_bytes: Bytes,
}
pub type ObservationFrameStream =
    std::pin::Pin<Box<dyn futures_util::Stream<Item = ObservationFrame> + Send>>;
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
use serde::Serialize;
use state_machine_core::{StateMachine, StateTag};

use tokio_util::sync::CancellationToken;

use super::observation_order::{ObservationOrder, ObservationPhase, SourceArrival, SourceEffect};
use crate::session::session_source::ObservationStream;
use agentstudio_gateway_contract::{
    local_gateway_wire::{
        EndedFrame, GapFrame, HeartbeatFrame, ItemFrame, ItemPhase, LivePieceFrame,
        MAX_ITEM_FRAME_BYTES, ProtocolErrorFrame, RequestId, SnapshotEndFrame, TextContent,
        ToolResponse, ToolResult,
    },
    observation_records::{
        Cursor, EndReason, GapReason, OrderedRecord, ResultReason, SessionObservation,
    },
    session_contract::SessionRef,
};

pub(crate) struct ObservationLimits {
    pub(crate) waiting_details: bool,
    pub(crate) turn_events: bool,
    pub(crate) max_events: usize,
    pub(crate) max_bytes: usize,
}

// Keep original records for replay validation. Downgrade
// only the copy sent to clients with the original closed queue schema.
fn is_queue(record: &OrderedRecord) -> bool {
    matches!(
        record.event,
        agentstudio_gateway_contract::observation_records::TranscriptEvent::QueueSnapshot { .. }
    )
}

fn original_queue(record: &mut OrderedRecord) {
    use agentstudio_gateway_contract::observation_records::{TranscriptEvent, WaitingPromptState};
    if let TranscriptEvent::QueueSnapshot {
        entries,
        unreadable_waiting,
        ..
    } = &mut record.event
    {
        *unreadable_waiting = None;
        entries.retain_mut(|entry| {
            entry.reason = None;
            match entry.state {
                WaitingPromptState::MayHaveBeenSent => return false,
                WaitingPromptState::CannotBeSent => entry.state = WaitingPromptState::Paused,
                WaitingPromptState::Queued | WaitingPromptState::Paused => {}
            }
            true
        });
    }
}
fn needs_turn_events(record: &OrderedRecord) -> bool {
    use agentstudio_gateway_contract::observation_records::TranscriptEvent;
    matches!(
        record.event,
        TranscriptEvent::TurnBaseline { .. }
            | TranscriptEvent::ApprovalsChanged
            | TranscriptEvent::AccountStateChanged { .. }
    )
}

struct EmittedRecords {
    turn_events: bool,
    waiting_details: bool,
    // Replay checks include every source record. Only visible items spend the reader's budget.
    items: Vec<OrderedRecord>,
    visible_count: usize,
    size: usize,
    position: Option<Cursor>,
}

impl EmittedRecords {
    fn visible_position(&self, cursor: Cursor) -> Cursor {
        if self.turn_events || self.position.is_none_or(|last| last.epoch != cursor.epoch) {
            return cursor;
        }
        let end = self
            .items
            .partition_point(|r| r.sequence <= cursor.sequence);
        let through = self.items.get(..end).unwrap_or_default();
        if through
            .last()
            .is_some_and(|r| r.sequence == cursor.sequence && needs_turn_events(r))
        {
            return Cursor {
                sequence: through
                    .iter()
                    .rev()
                    .find(|r| !needs_turn_events(r))
                    .map_or(0, |r| r.sequence),
                ..cursor
            };
        }
        cursor
    }

    fn append(&mut self, cursor: Cursor, record: OrderedRecord, limit: &ObservationLimits) -> bool {
        let Ok(bytes) = serde_json::to_vec(&record) else {
            return false;
        };
        if self.visible_count >= limit.max_events || self.size + bytes.len() > limit.max_bytes {
            return false;
        }
        self.items.push(record);
        self.visible_count += 1;
        self.size += bytes.len();
        self.position = Some(cursor);
        true
    }

    /// Counts a live piece's bytes against the byte limit. A piece is not a record and not a
    /// position, so it takes no event slot and leaves the position where it is.
    fn admit_piece(&mut self, bytes: usize, limit: &ObservationLimits) -> bool {
        if self.size + bytes > limit.max_bytes {
            return false;
        }
        self.size += bytes;
        true
    }

    fn terminal_result(
        &self,
        id: &RequestId,
        target: &SessionRef,
        source_epoch: u64,
        reason: ResultReason,
        mut records: Vec<OrderedRecord>,
    ) -> Option<ObservationFrame> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Generation {
            service_epoch: &'static str,
            generation: u64,
        }
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct BoundedResult<'record> {
            target: &'record SessionRef,
            generation: Generation,
            attached: bool,
            events: &'record [OrderedRecord],
            end_reason: ResultReason,
            continuation_gap: bool,
            epoch: u64,
        }
        if records.is_empty() {
            records.clone_from(&self.items);
        }
        if !self.turn_events {
            records.retain(|record| !needs_turn_events(record));
        }
        let visible = if self.waiting_details || !records.iter().any(is_queue) {
            None
        } else {
            let mut legacy = records.clone();
            legacy.iter_mut().for_each(original_queue);
            Some(legacy)
        };
        let result = BoundedResult {
            target,
            generation: Generation {
                service_epoch: "00000000-0000-4000-8000-000000000002",
                generation: 1,
            },
            attached: true,
            events: visible.as_deref().unwrap_or(&records),
            end_reason: reason,
            continuation_gap: true,
            epoch: source_epoch,
        };
        let response = ToolResponse {
            jsonrpc: "2.0",
            id: id.clone(),
            result: ToolResult {
                content: [TextContent {
                    kind: "text",
                    text: serde_json::to_string(&result).ok()?,
                }],
                structured_content: result,
                is_error: false,
            },
        };
        encode_frame("result", &response).or_else(|| {
            let covered = self
                .position
                .is_some_and(|cursor| cursor.epoch == source_epoch)
                && records.iter().all(|record| self.items.contains(record));
            if covered {
                encode_frame(
                    "ended",
                    &EndedFrame {
                        reason: EndReason::Completed,
                    },
                )
            } else {
                gap_frame(
                    self.position.map(|cursor| self.visible_position(cursor)),
                    GapReason::EventTooLarge,
                )
            }
        })
    }
}

pub(crate) fn encode_observation(
    observation: ObservationStream,
    cancellation: CancellationToken,
    id: RequestId,
    target: SessionRef,
    limits: ObservationLimits,
    clock: Arc<dyn LinkClock>,
    diagnostics: Arc<dyn DiagnosticSink>,
) -> ObservationFrameStream {
    let heartbeat = clock.now().after(HEARTBEAT_INTERVAL);
    diagnostics.emit(GatewayDiagnostic::ObservationOpen(id.clone()));
    let lease = ObservationLease {
        id: id.clone(),
        cancellation,
        clock,
        diagnostics,
    };
    let emitted = EmittedRecords {
        waiting_details: limits.waiting_details,
        turn_events: limits.turn_events,
        items: Vec::new(),
        visible_count: 0,
        size: 0,
        position: None,
    };
    let settings = Arc::new((id, target, limits));
    let body = stream::unfold(
        Some((
            observation,
            heartbeat,
            lease,
            ObservationPhase::History,
            emitted,
            settings,
        )),
        |session| async move {
            let (mut source, mut heartbeat, lease, mut phase, mut emitted, settings) = session?;
            let (id, target, limits) = &*settings;
            let next = loop {
                let arriving = tokio::select! {
                    item = source.next() => item?,
                    () = lease.clock.sleep_until(heartbeat) => {
                        let now = lease.clock.now();
                        let elapsed = now.as_millis().saturating_sub(heartbeat.as_millis());
                        let interval = u64::try_from(HEARTBEAT_INTERVAL.as_millis()).unwrap_or(u64::MAX);
                        heartbeat = now.after(Duration::from_millis(interval - elapsed % interval));
                        let timestamp = HeartbeatFrame { server_ts_ms: lease.clock.now_unix_ms() };
                        let frame = encode_frame("heartbeat", &timestamp)?;
                        return Some((frame, Some((source, heartbeat, lease, phase, emitted, settings))));
                    }
                };
                let checked = ObservationOrder::transition(
                    &phase,
                    SourceArrival {
                        observation: &arriving,
                        position: emitted.position,
                        emitted: &emitted.items,
                    },
                );
                match checked {
                    Ok((next_phase, effects)) => {
                        phase = next_phase;
                        match effects.as_slice() {
                            [SourceEffect::Forward] => match arriving {
                                SessionObservation::History { cursor, record }
                                | SessionObservation::Live { cursor, record }
                                    if !limits.turn_events && needs_turn_events(&record) =>
                                {
                                    emitted.items.push(record);
                                    emitted.position = Some(cursor);
                                }
                                _ => break arriving,
                            },
                            [SourceEffect::DiscardReplay] => {}
                            _ => return None,
                        }
                    }
                    Err(refusal) => {
                        lease
                            .diagnostics
                            .emit(GatewayDiagnostic::ObservationRefused {
                                request: id.clone(),
                                reason: format!("{refusal:?}"),
                            });
                        return None;
                    }
                }
            };
            let (bytes, terminal) = match next {
                next @ (SessionObservation::History { .. } | SessionObservation::Live { .. }) => {
                    let (phase, cursor, record) = match next {
                        SessionObservation::History { cursor, record } => {
                            (ItemPhase::History, cursor, record)
                        }
                        SessionObservation::Live { cursor, record } => {
                            (ItemPhase::Live, cursor, record)
                        }
                        _ => return None,
                    };
                    let mut frame = ItemFrame {
                        phase,
                        cursor: cursor.into(),
                        record,
                    };
                    let original = if !limits.waiting_details && is_queue(&frame.record) {
                        let original = frame.record.clone();
                        original_queue(&mut frame.record);
                        Some(original)
                    } else {
                        None
                    };
                    match encode_frame("item", &frame) {
                        Some(bytes)
                            if emitted.append(cursor, original.unwrap_or(frame.record), limits) =>
                        {
                            (bytes, false)
                        }
                        Some(_) => (
                            emitted.terminal_result(
                                id,
                                target,
                                cursor.epoch,
                                ResultReason::ResultLimitReached,
                                Vec::new(),
                            )?,
                            true,
                        ),
                        None => (
                            protocol_error_frame(
                                "frameTooLarge",
                                "Item frame exceeds the 512 KiB protocol limit",
                            )?,
                            true,
                        ),
                    }
                }
                SessionObservation::LivePiece { frame } => {
                    let epoch = emitted.position.map_or(0, |cursor| cursor.epoch);
                    match encode_frame("livePiece", &LivePieceFrame { frame }) {
                        Some(bytes)
                            if emitted.admit_piece(bytes.encoded_sse_bytes.len(), limits) =>
                        {
                            (bytes, false)
                        }
                        Some(_) => (
                            emitted.terminal_result(
                                id,
                                target,
                                epoch,
                                ResultReason::ResultLimitReached,
                                Vec::new(),
                            )?,
                            true,
                        ),
                        None => (
                            protocol_error_frame(
                                "frameTooLarge",
                                "Live piece frame exceeds the 512 KiB protocol limit",
                            )?,
                            true,
                        ),
                    }
                }
                SessionObservation::SnapshotEnd(cursor) => {
                    emitted.position = Some(cursor);
                    // Older readers require the cut to equal their last visible item.
                    let cursor = emitted.visible_position(cursor);
                    (
                        encode_frame(
                            "snapshotEnd",
                            &SnapshotEndFrame {
                                cursor: cursor.into(),
                            },
                        )?,
                        false,
                    )
                }
                SessionObservation::Gap { cursor, reason } => {
                    let position = match reason {
                        GapReason::EventTooLarge => emitted.position,
                        GapReason::Lag | GapReason::Epoch => Some(cursor),
                    };
                    (
                        gap_frame(
                            position.map(|cursor| emitted.visible_position(cursor)),
                            reason,
                        )?,
                        true,
                    )
                }
                SessionObservation::Ended(reason) => {
                    (encode_frame("ended", &EndedFrame { reason })?, true)
                }
                SessionObservation::Result {
                    epoch,
                    reason,
                    records,
                } => (
                    emitted.terminal_result(id, target, epoch, reason, records)?,
                    true,
                ),
            };
            let remaining = if terminal || phase.is_terminal() {
                drop(lease);
                drop(source);
                None
            } else {
                Some((source, heartbeat, lease, phase, emitted, settings))
            };
            Some((bytes, remaining))
        },
    );
    Box::pin(body)
}
struct ObservationLease {
    clock: Arc<dyn LinkClock>,
    diagnostics: Arc<dyn DiagnosticSink>,
    id: RequestId,
    cancellation: CancellationToken,
}

impl Drop for ObservationLease {
    fn drop(&mut self) {
        self.cancellation.cancel();
        self.diagnostics
            .emit(GatewayDiagnostic::ObservationClose(self.id.clone()));
    }
}

fn gap_frame(cursor: Option<Cursor>, reason: GapReason) -> Option<ObservationFrame> {
    encode_frame(
        "gap",
        &GapFrame {
            cursor: cursor.into(),
            reason,
        },
    )
}

fn protocol_error_frame(code: &str, message: &str) -> Option<ObservationFrame> {
    encode_frame(
        "protocolError",
        &ProtocolErrorFrame {
            code: code.to_owned(),
            message: message.to_owned(),
        },
    )
}

// Keep individual SSE frames below the existing bound, including JSON escaping.
// The client publishes only after receiving and validating the complete page.
pub(super) fn recovery_frames(
    page: &agentstudio_gateway_contract::session_read_wire::ReadPageReply,
) -> Option<Vec<ObservationFrame>> {
    let encoded = serde_json::to_string(page).ok()?;
    if encoded.len() > agentstudio_gateway_contract::local_gateway_wire::RESPONSE_BYTES {
        return None;
    }
    let mut remaining = encoded.as_str();
    let mut frames = Vec::new();
    while !remaining.is_empty() {
        let end = remaining.floor_char_boundary(MAX_ITEM_FRAME_BYTES / 6 - 1);
        let (part, rest) = remaining.split_at(end);
        frames.push(encode_frame(
            if rest.is_empty() {
                "recoveryEnd"
            } else {
                "recoveryPart"
            },
            &part,
        )?);
        remaining = rest;
    }
    Some(frames)
}

fn encode_frame<T: Serialize>(event: &'static str, value: &T) -> Option<ObservationFrame> {
    let string = serde_json::to_string(value).ok()?;
    if string.len() > MAX_ITEM_FRAME_BYTES {
        return None;
    }
    Some(ObservationFrame {
        event,
        encoded_sse_bytes: Bytes::from(format!("event: {event}\ndata: {string}\n\n")),
        json_data: string,
    })
}

#[cfg(test)]
#[path = "observation_stream_test.rs"]
mod tests;
