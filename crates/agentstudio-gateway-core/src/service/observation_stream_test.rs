use super::*;
use crate::session::recorded_source::fixture_target;
use agentstudio_gateway_contract::observation_records::{
    TranscriptEvent, TranscriptItem, TranscriptItemKind,
};

fn large_record(sequence: u64, fill: &str) -> OrderedRecord {
    OrderedRecord {
        sequence,
        event: TranscriptEvent::ItemStarted {
            item: TranscriptItem {
                item_id: format!("msg_{sequence}"),
                kind: TranscriptItemKind::AgentMessage,
                text: Some(fill.repeat(300_000)),
            },
        },
    }
}

#[test]
fn oversized_full_result_falls_back_only_when_its_items_were_emitted() {
    let emitted_record = large_record(10, "a");
    let cursor = Cursor {
        epoch: 1,
        sequence: 10,
    };
    let item = ItemFrame {
        phase: ItemPhase::Live,
        cursor: cursor.into(),
        record: emitted_record.clone(),
    };
    assert!(encode_frame("item", &item).is_some());
    let emitted = EmittedRecords {
        waiting_details: true,
        turn_events: true,
        items: vec![emitted_record.clone()],
        visible_count: 1,
        size: 300_000,
        position: Some(cursor),
    };
    let id = RequestId::Text("test".into());
    let target = fixture_target();

    let covered = emitted
        .terminal_result(
            &id,
            &target,
            cursor.epoch,
            ResultReason::DeadlineReached,
            vec![emitted_record.clone()],
        )
        .unwrap();
    let uncovered = emitted
        .terminal_result(
            &id,
            &target,
            cursor.epoch,
            ResultReason::DeadlineReached,
            vec![large_record(11, "b")],
        )
        .unwrap();

    let different_epoch = emitted
        .terminal_result(
            &id,
            &target,
            cursor.epoch + 1,
            ResultReason::DeadlineReached,
            vec![emitted_record],
        )
        .unwrap();

    assert_eq!(
        std::str::from_utf8(&covered.encoded_sse_bytes).unwrap(),
        "event: ended\ndata: {\"reason\":\"completed\"}\n\n"
    );
    assert_eq!(
        std::str::from_utf8(&uncovered.encoded_sse_bytes).unwrap(),
        "event: gap\ndata: {\"cursor\":{\"epoch\":\"1\",\"sequence\":\"10\"},\"reason\":\"eventTooLarge\"}\n\n"
    );
    assert_eq!(
        different_epoch, uncovered,
        "The same bytes in a new epoch do not establish coverage"
    );
}

#[tokio::test]
async fn a_live_piece_and_an_honest_ending_reach_the_screen_as_their_own_frames() {
    // Arrange
    let piece = r#"{"fromByte":3,"itemId":"item-b","kind":"textAddition","ordinal":3,"partId":"part-1","partRevision":3,"text":"lo"}"#;
    let cut = Cursor {
        epoch: 2,
        sequence: 0,
    };
    let observation: ObservationStream = Box::pin(stream::iter([
        SessionObservation::SnapshotEnd(cut),
        SessionObservation::LivePiece {
            frame:
                agentstudio_gateway_contract::observation_records::RawRouterFollowFrame::from_raw(
                    serde_json::value::RawValue::from_string(piece.to_owned()).unwrap(),
                ),
        },
        SessionObservation::Ended(EndReason::NotAdmitted),
    ]));

    // Act
    let response = encode_observation(
        observation,
        CancellationToken::new(),
        RequestId::Text("observe".into()),
        fixture_target(),
        ObservationLimits {
            waiting_details: true,
            turn_events: true,
            max_events: 10,
            max_bytes: 1024 * 1024,
        },
        Arc::new(crate::manual_clock_test::ManualLinkClock::at_unix_ms(0)),
        Arc::new(crate::ports::diagnostic_sink::NoopDiagnosticSink),
    );
    let body = response
        .map(|f| f.encoded_sse_bytes.to_vec())
        .collect::<Vec<_>>()
        .await
        .concat();

    // Assert
    assert_eq!(
        std::str::from_utf8(&body).unwrap(),
        format!(
            "event: snapshotEnd\ndata: {{\"cursor\":{{\"epoch\":\"2\",\"sequence\":\"0\"}}}}\n\n\
             event: livePiece\ndata: {{\"frame\":{piece}}}\n\n\
             event: ended\ndata: {{\"reason\":\"notAdmitted\"}}\n\n"
        )
    );
}

#[test]
fn each_follow_ending_has_its_own_name_on_the_wire() {
    let names: Vec<String> = [
        EndReason::Continue,
        EndReason::StartAgain,
        EndReason::Stop,
        EndReason::NotAdmitted,
        EndReason::Lost,
    ]
    .into_iter()
    .map(|reason| serde_json::to_string(&EndedFrame { reason }).unwrap())
    .collect();

    assert_eq!(
        names,
        [
            r#"{"reason":"continue"}"#,
            r#"{"reason":"startAgain"}"#,
            r#"{"reason":"stop"}"#,
            r#"{"reason":"notAdmitted"}"#,
            r#"{"reason":"lost"}"#,
        ]
    );
}

#[tokio::test]
async fn skipped_ticks_keep_the_original_phase_and_sample_injected_utc() {
    let clock = Arc::new(crate::manual_clock_test::ManualLinkClock::at_unix_ms(700));
    let mut frames = encode_observation(
        Box::pin(stream::pending()),
        CancellationToken::new(),
        RequestId::Integer(1),
        fixture_target(),
        ObservationLimits {
            waiting_details: true,
            turn_events: true,
            max_events: 1,
            max_bytes: 100,
        },
        clock.clone(),
        Arc::new(crate::ports::diagnostic_sink::NoopDiagnosticSink),
    );
    clock.advance(Duration::from_millis(35_100));
    let first = frames.next().await.unwrap();
    assert_eq!(first.event, "heartbeat");
    assert_eq!(
        first.json_data,
        serde_json::to_string(&HeartbeatFrame {
            server_ts_ms: 35_800
        })
        .unwrap()
    );
    clock.advance(Duration::from_millis(9_899));
    assert!(futures_util::poll!(frames.next()).is_pending());
    clock.advance(Duration::from_millis(1));
    let std::task::Poll::Ready(Some(second)) = futures_util::poll!(frames.next()) else {
        panic!("heartbeat drifted")
    };
    assert_eq!(
        second.json_data,
        serde_json::to_string(&HeartbeatFrame {
            server_ts_ms: 45_700
        })
        .unwrap()
    );
}

#[tokio::test]
async fn live_piece_budget_includes_every_sse_framing_byte() {
    let piece = r#"{"fromByte":3,"itemId":"item-b","kind":"textAddition","ordinal":3,"partId":"part-1","partRevision":3,"text":"lo"}"#;
    let wire = format!("event: livePiece\ndata: {{\"frame\":{piece}}}\n\n");
    for max_bytes in [wire.len() - 1, wire.len()] {
        let frame =
            agentstudio_gateway_contract::observation_records::RawRouterFollowFrame::from_raw(
                serde_json::value::RawValue::from_string(piece.into()).unwrap(),
            );
        let source = stream::iter([
            SessionObservation::SnapshotEnd(Cursor {
                epoch: 1,
                sequence: 0,
            }),
            SessionObservation::LivePiece { frame },
        ]);
        let mut frames = encode_observation(
            Box::pin(source),
            CancellationToken::new(),
            RequestId::Integer(1),
            fixture_target(),
            ObservationLimits {
                waiting_details: true,
                turn_events: true,
                max_events: 1,
                max_bytes,
            },
            Arc::new(crate::manual_clock_test::ManualLinkClock::at_unix_ms(0)),
            Arc::new(crate::ports::diagnostic_sink::NoopDiagnosticSink),
        );
        assert_eq!(frames.next().await.unwrap().event, "snapshotEnd");
        let next = frames.next().await.unwrap();
        if max_bytes == wire.len() {
            assert_eq!(next.encoded_sse_bytes.as_ref(), wire.as_bytes());
        } else {
            assert_eq!(next.event, "result");
            assert!(next.json_data.contains("resultLimitReached"));
            assert!(frames.next().await.is_none());
        }
    }
}

fn legacy_stream(
    source: Vec<SessionObservation>,
    max_events: usize,
    max_bytes: usize,
) -> ObservationFrameStream {
    encode_observation(
        Box::pin(stream::iter(source)),
        CancellationToken::new(),
        RequestId::Integer(1),
        fixture_target(),
        ObservationLimits {
            waiting_details: false,
            turn_events: false,
            max_events,
            max_bytes,
        },
        Arc::new(crate::manual_clock_test::ManualLinkClock::at_unix_ms(0)),
        Arc::new(crate::ports::diagnostic_sink::NoopDiagnosticSink),
    )
}

fn position(sequence: u64) -> Cursor {
    Cursor { epoch: 1, sequence }
}

fn visible_record() -> OrderedRecord {
    OrderedRecord {
        sequence: 1,
        event: TranscriptEvent::ReceiptStep,
    }
}

fn legacy_history() -> Vec<SessionObservation> {
    vec![
        SessionObservation::History {
            cursor: position(1),
            record: visible_record(),
        },
        SessionObservation::History {
            cursor: position(2),
            record: OrderedRecord {
                sequence: 2,
                event: TranscriptEvent::TurnBaseline { open_turn_id: None },
            },
        },
        SessionObservation::SnapshotEnd(position(2)),
    ]
}

#[tokio::test]
async fn hidden_history_and_live_hints_leave_both_legacy_limits_intact() {
    let exact = serde_json::to_vec(&visible_record()).unwrap().len();
    for (events, bytes) in [(1, usize::MAX), (usize::MAX, exact)] {
        let mut source = legacy_history();
        source.extend((3..1003).map(|sequence| SessionObservation::Live {
            cursor: position(sequence),
            record: OrderedRecord {
                sequence,
                event: TranscriptEvent::ApprovalsChanged,
            },
        }));
        source.push(SessionObservation::Ended(EndReason::Completed));

        let frames = legacy_stream(source, events, bytes)
            .collect::<Vec<_>>()
            .await;
        assert_eq!(
            frames.iter().map(|f| f.event).collect::<Vec<_>>(),
            ["item", "snapshotEnd", "ended"]
        );
        assert_eq!(
            frames[1].json_data,
            r#"{"cursor":{"epoch":"1","sequence":"1"}}"#
        );
    }
    for (events, bytes) in [(0, exact), (1, exact - 1)] {
        let mut frames = legacy_stream(legacy_history(), events, bytes);
        assert_eq!(frames.next().await.unwrap().event, "result");
        assert!(frames.next().await.is_none());
    }
}

#[tokio::test]
async fn legacy_gaps_resume_at_the_last_visible_record() {
    for ending in [
        SessionObservation::Gap {
            cursor: position(4),
            reason: GapReason::EventTooLarge,
        },
        SessionObservation::Gap {
            cursor: position(3),
            reason: GapReason::Lag,
        },
        SessionObservation::Gap {
            cursor: position(2),
            reason: GapReason::Epoch,
        },
        SessionObservation::Result {
            epoch: 1,
            reason: ResultReason::DeadlineReached,
            records: vec![large_record(4, "a")],
        },
    ] {
        let mut source = legacy_history();
        source.push(SessionObservation::Live {
            cursor: position(3),
            record: OrderedRecord {
                sequence: 3,
                event: TranscriptEvent::ApprovalsChanged,
            },
        });
        source.push(ending);
        let frames = legacy_stream(source, 10, 1024).collect::<Vec<_>>().await;
        let gap = frames.last().unwrap();
        assert_eq!(gap.event, "gap");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&gap.json_data).unwrap()["cursor"],
            serde_json::json!({"epoch":"1","sequence":"1"})
        );
    }
}

#[tokio::test]
async fn a_hidden_only_snapshot_and_gap_share_sequence_zero() {
    let mut source = legacy_history();
    source.remove(0);
    source.push(SessionObservation::Gap {
        cursor: position(3),
        reason: GapReason::EventTooLarge,
    });
    let frames = legacy_stream(source, 1, 1).collect::<Vec<_>>().await;
    assert_eq!(
        frames.iter().map(|f| f.event).collect::<Vec<_>>(),
        ["snapshotEnd", "gap"]
    );
    for frame in frames {
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&frame.json_data).unwrap()["cursor"],
            serde_json::json!({"epoch":"1","sequence":"0"})
        );
    }
}
