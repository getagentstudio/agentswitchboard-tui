use std::{collections::VecDeque, sync::Mutex};

use agentstudio_gateway_contract::{
    observation_records::{
        Cursor, EndReason, OrderedRecord, ResultReason, SessionObservation, TranscriptEvent,
        TranscriptItem, TranscriptItemKind,
    },
    session_contract::InspectResult,
};
use futures_util::stream;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;
use crate::{
    fixture::fixture_session_source::fixture_target, session::session_source::ObservationStream,
};

struct ScriptedSource {
    records: Mutex<Option<VecDeque<SessionObservation>>>,
    dropped: CancellationToken,
}

struct DropNotice(CancellationToken);

impl Drop for DropNotice {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

impl SessionSource for ScriptedSource {
    async fn inspect(&self, _: InspectArguments) -> Result<InspectResult, SessionSourceError> {
        Err(SessionSourceError::Unavailable)
    }

    async fn observe(
        &self,
        _: ObserveArguments,
        _: CancellationToken,
    ) -> Result<ObservationStream, SessionSourceError> {
        let records = self.records.lock().unwrap().take().unwrap();
        let lease = DropNotice(self.dropped.clone());
        Ok(Box::pin(stream::unfold(
            (records, lease),
            |(mut records, lease)| async move {
                records.pop_front().map(|record| (record, (records, lease)))
            },
        )))
    }
}

fn record(sequence: u64, content: String) -> OrderedRecord {
    OrderedRecord {
        sequence,
        event: TranscriptEvent::ItemStarted {
            item: TranscriptItem {
                item_id: format!("msg_{sequence}"),
                kind: TranscriptItemKind::Notice,
                text: Some(content),
            },
        },
    }
}

async fn run_source(records: Vec<SessionObservation>) -> String {
    run_source_with_headers(records, "").await
}

async fn run_source_with_headers(records: Vec<SessionObservation>, headers: &str) -> String {
    let work = tempfile::tempdir_in("/tmp").unwrap();
    std::fs::set_permissions(work.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = work.path().join("g.sock");
    let dropped = CancellationToken::new();
    let source = ScriptedSource {
        records: Mutex::new(Some(records.into())),
        dropped: dropped.clone(),
    };
    let target = fixture_target();
    let server = GatewayServer::bind(&socket, source, target.clone())
        .await
        .unwrap()
        .with_fixture_peer();
    let stop = CancellationToken::new();
    let serving = tokio::spawn(server.serve(stop.clone()));
    let body = serde_json::json!({
        "jsonrpc":"2.0", "id":"source-order", "method":"tools/call",
        "params":{"name":"events_observe", "arguments":{ "target":target,"timeoutSeconds":5,"maxEvents":99,"maxBytes":1048576 }}
    }).to_string();
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: gateway\r\nAgentStudio-Wire-Version: 1\r\nAccept: text/event-stream\r\n{headers}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut peer = tokio::net::UnixStream::connect(socket).await.unwrap();
    peer.write_all(request.as_bytes()).await.unwrap();
    let mut result = String::new();
    super::tests::watchdog(Duration::from_secs(2), peer.read_to_string(&mut result))
        .await
        .unwrap()
        .unwrap();
    super::tests::watchdog(Duration::from_secs(2), dropped.cancelled())
        .await
        .unwrap();
    stop.cancel();
    serving.await.unwrap().unwrap();
    result
}

#[tokio::test]
async fn unix_guard_preserves_prior_bytes_then_refuses_wrong_epoch_before_oversize_fallback() {
    let cursor = Cursor {
        epoch: 4,
        sequence: 7,
    };
    let response = run_source(vec![
        SessionObservation::History {
            cursor,
            record: record(7, "approved-first-record".into()),
        },
        SessionObservation::SnapshotEnd(cursor),
        SessionObservation::Result {
            epoch: 5,
            reason: ResultReason::DeadlineReached,
            records: vec![record(8, "x".repeat(614400))],
        },
        SessionObservation::Ended(EndReason::Completed),
    ])
    .await;
    assert!(response.contains("approved-first-record"));
    assert!(response.contains("event: snapshotEnd"));
    assert!(!response.contains("event: gap"), "{response}");
    assert!(!response.contains("event: ended"), "{response}");
    assert!(!response.contains("event: result"), "{response}");
}

#[tokio::test]
async fn unix_guard_refuses_live_before_cut_without_polling_later_source_items() {
    let response = run_source(vec![
        SessionObservation::Live {
            cursor: Cursor {
                epoch: 1,
                sequence: 1,
            },
            record: record(1, "refused-live-record".into()),
        },
        SessionObservation::Ended(EndReason::Completed),
    ])
    .await;
    assert!(response.starts_with("HTTP/1.1 200 OK"));
    assert!(!response.contains("event: "), "{response}");
}

#[tokio::test]
async fn unix_guard_preserves_valid_replay_and_consecutive_result_suffix() {
    let cursor = Cursor {
        epoch: 4,
        sequence: 7,
    };
    let first = record(7, "validated-history".into());
    let response = run_source(vec![
        SessionObservation::History {
            cursor,
            record: first.clone(),
        },
        SessionObservation::SnapshotEnd(cursor),
        SessionObservation::Result {
            epoch: 4,
            reason: ResultReason::DeadlineReached,
            records: vec![first, record(8, "validated-suffix".into())],
        },
        SessionObservation::Ended(EndReason::Completed),
    ])
    .await;
    assert!(response.contains("event: snapshotEnd"));
    assert!(response.contains("event: result"));
    assert!(response.contains("validated-suffix"));
    assert!(!response.contains("event: ended"));
}

#[tokio::test]
async fn unix_guard_rejects_divergent_reversed_and_rewound_results_as_whole_records() {
    let cursor = Cursor {
        epoch: 4,
        sequence: 7,
    };
    let prior = record(7, "approved-history".into());
    let suffix = record(8, "valid-prefix-of-rejected-result".into());
    for invalid in [
        vec![record(7, "divergent-replay".into())],
        vec![suffix.clone(), prior.clone()],
        vec![suffix, record(6, "rewound-position".into())],
    ] {
        let response = run_source(vec![
            SessionObservation::History {
                cursor,
                record: prior.clone(),
            },
            SessionObservation::SnapshotEnd(cursor),
            SessionObservation::Result {
                epoch: 4,
                reason: ResultReason::DeadlineReached,
                records: invalid,
            },
            SessionObservation::Ended(EndReason::Completed),
        ])
        .await;
        assert!(response.contains("approved-history"));
        assert!(response.contains("event: snapshotEnd"));
        assert!(!response.contains("event: result"));
        assert!(!response.contains("event: ended"));
        assert!(!response.contains("event: gap"));
        assert!(!response.contains("valid-prefix-of-rejected-result"));
    }
}

// Closed wire shapes from 3f72825. Unknown fields and states must fail here.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OriginalEntry {
    entry_id: String,
    version: std::num::NonZeroU32,
    order: std::num::NonZeroU32,
    state: OriginalState,
    preview: String,
}
#[derive(serde::Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
enum OriginalState {
    Queued,
    Paused,
}
#[derive(serde::Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
enum OriginalEvent {
    QueueSnapshot {
        entries: Vec<OriginalEntry>,
        paused: Option<agentstudio_gateway_contract::observation_records::QueuePauseReason>,
    },
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct OriginalRecord {
    sequence: u64,
    event: OriginalEvent,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct OriginalCursor {
    epoch: String,
    sequence: String,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct OriginalItem {
    phase: String,
    cursor: OriginalCursor,
    record: OriginalRecord,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct OriginalCut {
    cursor: OriginalCursor,
}

fn waiting_record(sequence: u64) -> OrderedRecord {
    use serde_json::json;
    let entries=["queued","paused","cannotBeSent","mayHaveBeenSent"].into_iter().enumerate().map(|(i,state)|json!({
        "entryId":format!("id-{i}"),"version":1,"order":i+1,"preview":"prompt","state":state,"reason":"blocked"
    })).collect::<Vec<_>>();
    serde_json::from_value(json!({"sequence":sequence,"event":{"kind":"queueSnapshot","entries":entries,"unreadableWaiting":3,"paused":"restart"}})).unwrap()
}

fn check_original(record: OriginalRecord, sequence: u64) {
    assert_eq!(record.sequence, sequence);
    let OriginalEvent::QueueSnapshot { entries, paused } = record.event;
    assert!(paused.is_some());
    assert_eq!(entries.len(), 3);
    for (i, entry) in entries.iter().enumerate() {
        assert_eq!(entry.entry_id, format!("id-{i}"));
        assert_eq!(entry.order.get() as usize, i + 1);
        assert_eq!(entry.version.get(), 1);
        assert_eq!(entry.preview, "prompt");
        assert_eq!(
            entry.state,
            if i == 0 {
                OriginalState::Queued
            } else {
                OriginalState::Paused
            }
        );
    }
}

#[tokio::test]
async fn waiting_details_are_opt_in_for_history_live_and_both_result_encodings() {
    use serde_json::Value;
    for (headers, extended) in [
        ("", false),
        ("agentstudio-session-directory: 1\r\n", false),
        ("agentstudio-waiting-details: 1\r\n", true),
    ] {
        let first = Cursor {
            epoch: 4,
            sequence: 7,
        };
        let response = run_source_with_headers(
            vec![
                SessionObservation::History {
                    cursor: first,
                    record: waiting_record(7),
                },
                SessionObservation::SnapshotEnd(first),
                SessionObservation::Live {
                    cursor: Cursor {
                        epoch: 4,
                        sequence: 8,
                    },
                    record: waiting_record(8),
                },
                SessionObservation::Result {
                    epoch: 4,
                    reason: ResultReason::DeadlineReached,
                    records: vec![waiting_record(7), waiting_record(8), waiting_record(9)],
                },
            ],
            headers,
        )
        .await;
        let data = response
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .collect::<Vec<_>>();
        assert_eq!(data.len(), 4);
        let cut: OriginalCut = serde_json::from_str(data[1]).unwrap();
        assert_eq!(cut.cursor.sequence, "7");
        assert_eq!(cut.cursor.epoch, "4");
        for (i, phase, sequence) in [(0, "history", 7), (2, "live", 8)] {
            if extended {
                let frame: Value = serde_json::from_str(data[i]).unwrap();
                assert_eq!(
                    frame["record"],
                    serde_json::to_value(waiting_record(sequence)).unwrap()
                );
                assert!(serde_json::from_str::<OriginalItem>(data[i]).is_err());
            } else {
                let frame: OriginalItem = serde_json::from_str(data[i]).unwrap();
                assert_eq!(frame.phase, phase);
                assert_eq!(frame.cursor.epoch, "4");
                assert_eq!(frame.cursor.sequence, sequence.to_string());
                check_original(frame.record, sequence);
            }
        }
        let result: Value = serde_json::from_str(data[3]).unwrap();
        let structured = &result["result"]["structuredContent"];
        let text: Value =
            serde_json::from_str(result["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(structured, &text);
        let events = structured["events"].as_array().unwrap();
        assert_eq!(events.len(), 3);
        for (sequence, event) in (7..=9).zip(events) {
            if extended {
                assert_eq!(
                    event,
                    &serde_json::to_value(waiting_record(sequence)).unwrap()
                );
            } else {
                check_original(serde_json::from_value(event.clone()).unwrap(), sequence);
            }
        }
    }
}

#[tokio::test]
async fn legacy_watch_keeps_its_last_item_cursor_and_never_decodes_new_kinds() {
    use serde_json::{Value, json};
    for (headers, extended) in [
        ("", false),
        ("agentstudio-waiting-details: 1\r\n", false),
        ("agentstudio-turn-events: 1\r\n", true),
    ] {
        let at = |sequence| Cursor { epoch: 1, sequence };
        let response = run_source_with_headers(
            vec![
                SessionObservation::History {
                    cursor: at(1),
                    record: record(1, "first".into()),
                },
                SessionObservation::History {
                    cursor: at(2),
                    record: OrderedRecord {
                        sequence: 2,
                        event: TranscriptEvent::TurnBaseline {
                            open_turn_id: Some("external".into()),
                        },
                    },
                },
                SessionObservation::SnapshotEnd(at(2)),
                SessionObservation::Live {
                    cursor: at(3),
                    record: OrderedRecord {
                        sequence: 3,
                        event: TranscriptEvent::ApprovalsChanged,
                    },
                },
                SessionObservation::Live {
                    cursor: at(4),
                    record: record(4, "second".into()),
                },
                SessionObservation::Result {
                    epoch: 1,
                    reason: ResultReason::DeadlineReached,
                    records: vec![],
                },
            ],
            headers,
        )
        .await;
        let data = response
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .map(|text| serde_json::from_str::<Value>(text).unwrap())
            .collect::<Vec<_>>();
        let cut = if extended { 2 } else { 1 };
        assert_eq!(data[cut]["cursor"]["sequence"], cut.to_string());
        let last = data.last().unwrap();
        let replay = &last["result"]["structuredContent"];
        assert_eq!(
            replay,
            &serde_json::from_str::<Value>(last["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap()
        );
        let records = data
            .iter()
            .filter_map(|v| v.get("record"))
            .collect::<Vec<_>>();
        assert_eq!(replay["events"], json!(records));
        assert_eq!(records.len(), if extended { 4 } else { 2 });
        if extended {
            assert_eq!(
                records[1]["event"],
                json!({"kind":"turnBaseline","openTurnId":"external"})
            );
            assert_eq!(records[2]["event"]["kind"], "approvalsChanged");
        } else {
            assert!(!response.contains("turnBaseline") && !response.contains("approvalsChanged"));
        }
    }
}
