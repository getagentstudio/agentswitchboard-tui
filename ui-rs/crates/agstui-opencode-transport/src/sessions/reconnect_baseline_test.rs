use super::*;

#[tokio::test]
async fn reconnect_break_loses_or_doubles_zero_messages_including_mid_turn() {
    use agstui_projection::ProjectedItem;
    for mid_turn in [false, true] {
        let (transport, backend) = setup();
        open(&transport).await;
        let generation = transport.lock().generation;
        let target = transport.lock().focused.clone().unwrap();
        let page = |event, items: Vec<RawRouterItem>| ReadPageReply::Ok {
            target: target.clone(),
            page: AssembledPage {
                pin_id: "cut".into(),
                as_of: SessionPosition::SavedHistory {
                    history_id: "h".into(),
                    event: DecimalPosition(event),
                },
                older: PageEdge::More {
                    from: DecimalPosition(2),
                },
                newer: PageEdge::Exhausted,
                hit: None,
                hit_depth: None,
                messages: items
                    .into_iter()
                    .map(|item| MessageGroup { items: vec![item] })
                    .collect(),
            },
        };
        {
            let mut screen = transport.lock();
            let projection = &mut screen.attachment.as_mut().unwrap().projection;
            let (ticket, _) = projection.refresh_newest();
            projection
                .publish(
                    ticket,
                    page(
                        60,
                        vec![
                            message_item(2, None, "question"),
                            message_item(3, Some(3), if mid_turn { "" } else { "complete" }),
                        ],
                    ),
                )
                .unwrap();
        }
        if mid_turn {
            for frame in [
                json!({"kind":"openText","ordinal":1,"partRevision":2,"itemId":"i3","partId":"p","text":{"text":"hel","cut":false}}),
                json!({"kind":"textAddition","ordinal":2,"partRevision":2,"itemId":"i3","partId":"p","fromByte":3,"text":"lo"}),
            ] {
                transport
                    .apply_event(
                        generation,
                        SessionObservation::LivePiece {
                            frame: serde_json::from_str(&frame.to_string()).unwrap(),
                        },
                    )
                    .unwrap();
            }
        }
        transport
            .apply_event(generation, SessionObservation::Ended(EndReason::Lost))
            .unwrap();
        let cursor = Cursor {
            epoch: 9,
            sequence: 1,
        };
        let mut stream: agstui_driving_core::ObservationStream = stream::iter([
            Ok(SessionObservation::History {
                cursor,
                record: OrderedRecord {
                    sequence: 1,
                    event: TranscriptEvent::TurnBaseline { open_turn_id: None },
                },
            }),
            Ok(SessionObservation::SnapshotEnd(cursor)),
        ])
        .chain(stream::pending())
        .boxed();
        let final_text = if mid_turn { "hello world" } else { "complete" };
        let recovered = page(
            65,
            vec![
                message_item(2, None, "question"),
                message_item(3, Some(3), final_text),
                message_item(4, None, "followup"),
                message_item(5, Some(5), "answer"),
            ],
        );
        let reads = backend.page_calls.load(Ordering::SeqCst);
        transport
            .restore_follow(
                generation,
                &target,
                &mut stream,
                &Arc::default(),
                Some(recovered),
            )
            .await
            .unwrap();
        assert_eq!(backend.page_calls.load(Ordering::SeqCst), reads);
        transport
            .with_projection(|projection| {
                let messages = projection.messages();
                let actual = messages
                    .iter()
                    .flat_map(|m| &m.items)
                    .map(|item| match item {
                        ProjectedItem::AssistantMessage { item_id, text }
                        | ProjectedItem::UserMessage { item_id, text, .. } => {
                            (item_id.as_str(), text.text.as_str())
                        }
                        _ => panic!("unexpected item"),
                    })
                    .collect::<Vec<_>>();
                assert_eq!(
                    actual,
                    [
                        ("i2", "question"),
                        ("i3", final_text),
                        ("i4", "followup"),
                        ("i5", "answer")
                    ]
                );
                assert_eq!(projection.as_of().unwrap().event().0, 65);
                assert!(!projection.approvals_fenced());
            })
            .unwrap();
    }
}

#[tokio::test]
async fn focus_of_a_known_chat_does_not_wait_for_a_list_read() {
    use agstui_driving_core::DriveEvent;
    let (transport, backend) = super::super::setup_with_backend(Backend {
        extra_sessions: 1,
        ..Default::default()
    });
    open(&transport).await;
    let _read = transport.list_refresh_lock.lock().await;
    let mut arguments = transport.list_arguments();
    arguments.directory_read =
        Some(agentstudio_gateway_contract::session_list_wire::DirectoryRead::Catchup);
    let requested = transport.lock().core.apply(DriveEvent::RequestSessionList {
        arguments,
        now_ms: 0,
    });
    assert_eq!(requested.len(), 1);
    let before = backend.focus_calls.load(Ordering::SeqCst);
    let focus = transport.begin_focus_navigation("ses_1");
    assert_eq!(
        transport
            .open_session_with_navigation("ses_1", focus)
            .now_or_never(),
        Some(true)
    );
    assert_eq!(backend.focus_calls.load(Ordering::SeqCst), before + 1);
    assert_eq!(
        transport.lock().focused.as_ref().unwrap().session_id,
        "ses_1"
    );
}

#[tokio::test]
async fn identical_catchup_keeps_the_painted_picker_generation() {
    let (transport, backend) = setup();
    assert!(transport.refresh_sessions().await);
    let painted = transport.with_driving_core(|core| core.session_list().clone());
    assert!(transport.catchup_sessions().await);
    assert_eq!(backend.directory_reads.load(Ordering::SeqCst), 2);
    transport.with_driving_core(|core| assert_eq!(core.session_list(), &painted));
}
