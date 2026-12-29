use crate::{
    HttpResponse,
    gateway_envelope::{WireRecord, decode_result, transport},
};
use agentstudio_gateway_contract::{
    local_gateway_wire::ProtocolErrorFrame,
    observation_records::{
        Cursor, EndReason, GapReason, OrderedRecord, RawRouterFollowFrame, ResultReason,
        SessionObservation as Event, TranscriptEvent,
    },
    session_contract::SessionRef,
};
use agstui_driving_core::{BackendError, ObservationStream};
use futures_util::stream;
use serde::{Deserialize, de::DeserializeOwned};
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireCursor {
    epoch: String,
    sequence: String,
}
impl WireCursor {
    fn parse(self) -> Result<Cursor, BackendError> {
        let decimal = |s: String| {
            s.parse::<u64>()
                .ok()
                .filter(|n| n.to_string() == s)
                .ok_or_else(|| transport("invalid decimal cursor"))
        };
        Ok(Cursor {
            epoch: decimal(self.epoch)?,
            sequence: decimal(self.sequence)?,
        })
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Terminal {
    target: SessionRef,
    attached: bool,
    events: Vec<WireRecord>,
    epoch: u64,
    end_reason: ResultReason,
    #[serde(rename = "generation")]
    _generation: Generation,
    #[serde(rename = "continuationGap")]
    _gap: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Generation {
    #[serde(rename = "serviceEpoch")]
    _service: String,
    #[serde(rename = "generation")]
    _value: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Item {
    phase: String,
    cursor: WireCursor,
    record: WireRecord,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    cursor: WireCursor,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Piece {
    frame: RawRouterFollowFrame,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ended {
    reason: EndReason,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Gap {
    cursor: Option<WireCursor>,
    reason: GapReason,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Heartbeat {
    #[serde(rename = "serverTsMs")]
    _time: u64,
}

fn parse<T: DeserializeOwned>(text: &str) -> Result<T, BackendError> {
    serde_json::from_str(text).map_err(transport)
}
#[derive(Default)]
struct Order {
    live: bool,
    position: Option<Cursor>,
    seen: BTreeMap<u64, OrderedRecord>,
    bytes: usize,
}
impl Order {
    fn item(&mut self, item: Item, bytes: usize) -> Result<Option<Event>, BackendError> {
        let cursor = item.cursor.parse()?;
        let record = item.record.decode()?;
        if item.phase != if self.live { "live" } else { "history" }
            || cursor.sequence != record.sequence
            || matches!(record.event, TranscriptEvent::ResyncRequired { .. })
            || self.position.is_some_and(|p| p.epoch != cursor.epoch)
        {
            return Err(transport("observation phase or cursor mismatch"));
        }
        if let Some(previous) = self.seen.get(&record.sequence) {
            return if previous == &record {
                Ok(None)
            } else {
                Err(transport("divergent replay"))
            };
        }
        self.bytes += bytes;
        if self.position.is_some_and(|p| p.sequence >= cursor.sequence)
            || self.seen.len() >= 4096
            || self.bytes > 4 * 1024 * 1024
        {
            return Err(transport("invalid observation order or budget"));
        }
        self.position = Some(cursor);
        self.seen.insert(record.sequence, record.clone());
        Ok(Some(if self.live {
            Event::Live { cursor, record }
        } else {
            Event::History { cursor, record }
        }))
    }
    fn result(&self, result: Terminal, target: &SessionRef) -> Result<Event, BackendError> {
        if &result.target != target
            || !result.attached
            || self.live && self.position.is_none_or(|p| p.epoch != result.epoch)
        {
            return Err(transport("terminal target mismatch"));
        }
        let mut records = Vec::new();
        let mut previous = None::<OrderedRecord>;
        for wire in result.events {
            let record = wire.decode()?;
            if previous.as_ref() == Some(&record) {
                continue;
            }
            if previous
                .as_ref()
                .is_some_and(|p| p.sequence >= record.sequence)
                || matches!(record.event, TranscriptEvent::ResyncRequired { .. })
            {
                return Err(transport("invalid result order"));
            }
            previous = Some(record.clone());
            if let Some(old) = self.seen.get(&record.sequence) {
                if old != &record {
                    return Err(transport("divergent terminal replay"));
                }
            } else if self.live {
                if self.position.is_some_and(|p| p.sequence >= record.sequence) {
                    return Err(transport("invalid result suffix"));
                }
                records.push(record)
            }
        }
        Ok(Event::Result {
            epoch: result.epoch,
            reason: result.end_reason,
            records,
        })
    }
}

pub(crate) fn observations(
    response: HttpResponse,
    id: String,
    target: SessionRef,
) -> ObservationStream {
    Box::pin(stream::try_unfold(
        (Some(response), Order::default(), id, target),
        |(response, mut order, id, target)| async move {
            let Some(mut response) = response else {
                return Ok(None);
            };
            loop {
                let (event, data) = response
                    .next_event()
                    .await
                    .map_err(transport)?
                    .ok_or_else(|| transport("missing terminal frame"))?;
                let observation = match event.as_str() {
                    "item" => {
                        let Some(item) = order.item(parse(&data)?, data.len())? else {
                            continue;
                        };
                        item
                    }
                    "snapshotEnd" => {
                        let cursor = parse::<Snapshot>(&data)?.cursor.parse()?;
                        if order.live || order.position.is_some_and(|p| p != cursor) {
                            return Err(transport("invalid snapshot cut"));
                        }
                        order.live = true;
                        order.position = Some(cursor);
                        Event::SnapshotEnd(cursor)
                    }
                    "livePiece" if order.live => Event::LivePiece {
                        frame: parse::<Piece>(&data)?.frame,
                    },
                    "heartbeat" => {
                        parse::<Heartbeat>(&data)?;
                        continue;
                    }
                    "gap" => {
                        let gap = parse::<Gap>(&data)?;
                        let cursor = gap.cursor.map(WireCursor::parse).transpose()?;
                        if matches!(gap.reason, GapReason::EventTooLarge)
                            && cursor != order.position
                        {
                            return Err(transport("wrong gap cursor"));
                        }
                        match cursor {
                            Some(cursor) => Event::Gap {
                                cursor,
                                reason: gap.reason,
                            },
                            None if matches!(gap.reason, GapReason::EventTooLarge) => {
                                Event::Ended(EndReason::StartAgain)
                            }
                            None => return Err(transport("missing gap cursor")),
                        }
                    }
                    "ended" => Event::Ended(parse::<Ended>(&data)?.reason),
                    "result" => order.result(decode_result(data.as_bytes(), &id)?, &target)?,
                    "protocolError" => {
                        let ProtocolErrorFrame { code, message } = parse(&data)?;
                        if code != "frameTooLarge" {
                            return Err(transport(format!("gateway protocol error: {message}")));
                        }
                        Event::Ended(EndReason::StartAgain)
                    }
                    _ => return Err(transport("unknown or invalid gateway event")),
                };
                let terminal = matches!(
                    observation,
                    Event::Gap { .. } | Event::Ended(_) | Event::Result { .. }
                );
                if terminal && response.next_event().await.map_err(transport)?.is_some() {
                    return Err(transport("data after terminal frame"));
                }
                return Ok(Some((
                    observation,
                    ((!terminal).then_some(response), order, id, target),
                )));
            }
        },
    ))
}

#[cfg(test)]
#[path = "gateway_events_test.rs"]
mod tests;
