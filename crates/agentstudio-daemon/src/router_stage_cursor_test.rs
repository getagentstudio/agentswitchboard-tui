//! Stage order, count and connection lifetime.
use super::*;
#[tokio::test]
async fn a_stages_pieces_go_at_their_running_byte_offsets() {
    // Arrange: pieces of 3, 5 (one two-byte character) and 2 bytes.
    let taken = r#"{"kind":"pieceTaken"}"#;
    let mut router = stub_router(StubAnswer::Content(taken.to_owned())).await;
    let mut harness = harness(router.address);
    let payloads: [&str; 3] = ["abc", "défg", "hi"];

    // Act: each piece after the last was answered, as the link sends them.
    let mut seen = Vec::new();
    for (stage_seq, payload) in (0_u32..).zip(payloads) {
        let now = harness.bridge.append_stage_piece_on(
            key(10 + u64::from(stage_seq)),
            &piece(stage_seq, payload.as_bytes()),
            Some(&ticket()),
        );
        assert_eq!(now, CommandAnswer::Later);
        let (_, outcome) = harness.next_answer().await;
        assert_eq!(outcome, answered(taken));
        seen.push(router.seen.recv().await.unwrap());
    }

    // Assert
    let appended: Vec<(String, u64, String, String)> = seen
        .iter()
        .map(|seen| {
            let arguments = &seen.body["params"]["arguments"];
            (
                seen.body["params"]["name"].as_str().unwrap().to_owned(),
                arguments["offset"].as_u64().unwrap(),
                arguments["stageId"].as_str().unwrap().to_owned(),
                arguments["piece"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    let append = "session_command_stage_append".to_owned();
    assert_eq!(
        appended,
        vec![
            (append.clone(), 0, "stage-1".to_owned(), "abc".to_owned()),
            (append.clone(), 3, "stage-1".to_owned(), "défg".to_owned()),
            (append, 8, "stage-1".to_owned(), "hi".to_owned()),
        ]
    );
}

#[tokio::test]
async fn a_piece_out_of_order_or_not_text_is_refused_never_sent_and_moves_nothing() {
    // Arrange: one piece already taken.
    let mut router = stub_router(StubAnswer::Content(r#"{"kind":"pieceTaken"}"#.to_owned())).await;
    let mut harness = harness(router.address);
    harness
        .bridge
        .append_stage_piece_on(key(10), &piece(0, b"abc"), Some(&ticket()));
    harness.next_answer().await;
    router.seen.recv().await.unwrap();

    // Act: a repeat, a gap, a new stage not from 0, and a cut character.
    let mut from_one = piece(1, b"x");
    from_one.stage_id = "stage-2".to_owned();
    let answers = [
        harness
            .bridge
            .append_stage_piece_on(key(11), &piece(0, b"abc"), Some(&ticket())),
        harness
            .bridge
            .append_stage_piece_on(key(12), &piece(2, b"x"), Some(&ticket())),
        harness
            .bridge
            .append_stage_piece_on(key(13), &from_one, Some(&ticket())),
        harness
            .bridge
            .append_stage_piece_on(key(14), &piece(1, &[0xc3]), Some(&ticket())),
    ];

    // Assert
    let bad = refused(CommandRefusalReason::BadRequest);
    assert_eq!(answers, [bad.clone(), bad.clone(), bad.clone(), bad]);
    assert_eq!(harness.started(), 1);
    assert!(router.seen.try_recv().is_err());
    assert_eq!(
        harness
            .bridge
            .commands
            .progress
            .lock()
            .unwrap()
            .cursors
            .get(&(LINK, "stage-1".to_owned())),
        Some(&StageCursor {
            next_seq: 1,
            next_offset: 3
        })
    );
}

#[tokio::test]
async fn a_finalize_or_cancel_lets_go_of_the_stage_it_names() {
    // Arrange: two open stages.
    let router = stub_router(StubAnswer::Content("{}".to_owned())).await;
    let mut harness = harness(router.address);
    for (request, stage) in [(10, "stage-1"), (11, "stage-2")] {
        let mut first = piece(0, b"abc");
        first.stage_id = stage.to_owned();
        harness
            .bridge
            .append_stage_piece_on(key(request), &first, Some(&ticket()));
        harness.next_answer().await;
    }
    let finalize = call(
        CommandCallKind::StageFinalize,
        r#"{"stageId":"stage-1","requestId":"r"}"#,
    );
    let cancel = call(CommandCallKind::StageCancel, r#"{"stageId":"stage-2"}"#);

    // Act
    harness
        .bridge
        .call_command_on(key(20), &finalize, Some(&ticket()));
    let after_finalize: Vec<String> = harness
        .bridge
        .commands
        .progress
        .lock()
        .unwrap()
        .cursors
        .keys()
        .map(|(_, stage)| stage.clone())
        .collect();
    harness
        .bridge
        .call_command_on(key(21), &cancel, Some(&ticket()));

    // Assert
    assert_eq!(after_finalize, vec!["stage-2".to_owned()]);
    assert!(
        harness
            .bridge
            .commands
            .progress
            .lock()
            .unwrap()
            .cursors
            .is_empty()
    );
    assert_eq!(harness.next_answer().await.1, answered("{}"));
    assert_eq!(harness.next_answer().await.1, answered("{}"));
}

#[tokio::test]
async fn a_new_stage_past_the_cursor_bound_has_no_room() {
    // Arrange: every cursor taken.
    let mut router = stub_router(StubAnswer::Content("{}".to_owned())).await;
    let mut harness = harness(router.address);
    for stage in 0..MAX_STAGE_CURSORS {
        harness
            .bridge
            .commands
            .progress
            .lock()
            .unwrap()
            .cursors
            .insert(
                (LinkSerial(9), format!("held-{stage}")),
                StageCursor {
                    next_seq: 1,
                    next_offset: 1,
                },
            );
    }

    // Act
    let now = harness
        .bridge
        .append_stage_piece_on(key(10), &piece(0, b"abc"), Some(&ticket()));

    // Assert
    assert_eq!(now, refused(CommandRefusalReason::NoRoom));
    assert_eq!(harness.started(), 0);
    assert!(router.seen.try_recv().is_err());
}

#[tokio::test]
async fn a_call_in_flight_when_its_connection_closes_is_aborted_never_answered_or_resent() {
    // Arrange: a call the Router holds open, and stages on this and another
    // connection.
    let mut router = stub_router(StubAnswer::Hold).await;
    let mut harness = harness(router.address);
    let submit = call(CommandCallKind::Submit, r#"{"requestId":"r-5"}"#);
    harness
        .bridge
        .call_command_on(key(30), &submit, Some(&ticket()));
    router.seen.recv().await.unwrap();
    let cursor = StageCursor {
        next_seq: 1,
        next_offset: 3,
    };
    for link in [LINK, LinkSerial(4)] {
        harness
            .bridge
            .commands
            .progress
            .lock()
            .unwrap()
            .cursors
            .insert((link, "stage-1".to_owned()), cursor);
    }

    // Act
    harness.bridge.connection_closed_on(LINK);
    router.closed.recv().await.unwrap();

    // Assert: the Router's connection was dropped with the call, which never
    // answered and was never sent again.
    assert_eq!(
        BridgeCounters::read(&harness.counters.command_calls_aborted),
        1
    );
    assert!(harness.answers.try_recv().is_err());
    assert!(router.seen.try_recv().is_err());
    assert_eq!(harness.started(), 1);
    assert!(harness.bridge.commands.tasks.is_empty());
    let kept: Vec<LinkSerial> = harness
        .bridge
        .commands
        .progress
        .lock()
        .unwrap()
        .cursors
        .keys()
        .map(|(link, _)| *link)
        .collect();
    assert_eq!(kept, vec![LinkSerial(4)]);
}
