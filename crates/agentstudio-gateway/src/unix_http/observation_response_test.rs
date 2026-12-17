use super::*;
use crate::fixture::fixture_session_source::fixture_target;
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
        items: vec![emitted_record.clone()],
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
        std::str::from_utf8(&covered).unwrap(),
        "event: ended\ndata: {\"reason\":\"completed\"}\n\n"
    );
    assert_eq!(
        std::str::from_utf8(&uncovered).unwrap(),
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
            max_events: 10,
            max_bytes: 1024 * 1024,
        },
    );
    let body = response.into_body().collect().await.unwrap().to_bytes();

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
