use super::*;

#[tokio::test]
async fn reconnect_finds_an_open_turn_older_than_the_newest_page() {
    use agentstudio_gateway_contract::observation_records::TurnActivity;
    let mut history = vec![OrderedRecord {
        sequence: 1,
        event: TranscriptEvent::TurnActivity {
            turn_id: "external".into(),
            activity: TurnActivity::Running,
        },
    }];
    for seq in 2..=70 {
        history.push(record(
            seq,
            &format!("msg-{seq}"),
            TranscriptItemKind::UserMessage,
            "saved",
        ));
    }
    history.push(OrderedRecord {
        sequence: 71,
        event: TranscriptEvent::ApprovalsChanged,
    });
    history.push(OrderedRecord {
        sequence: 72,
        event: TranscriptEvent::QueueSnapshot {
            entries: vec![],
            paused: None,
            unreadable_waiting: None,
        },
    });
    let source = Arc::new(FixtureSessionSource::from_records(1, history));
    let request = ObserveArguments {
        target: fixture_target(),
        timeout_seconds: 5,
        max_events: 4096,
        max_bytes: 1048576,
        after_sequence: None,
        epoch: None,
    };
    for expected in [Some("external"), None] {
        let mut stream = source
            .observe(request.clone(), CancellationToken::new())
            .await
            .unwrap();
        let page = read(&source, page_request(SourcePageSelector::Newest, 64)).await;
        assert_eq!(page.items.len(), 64);
        for item in page.items {
            let Some(SessionObservation::History { record, .. }) = stream.next().await else {
                panic!("missing item")
            };
            assert_eq!(record.event, TranscriptEvent::SessionItem { item });
        }
        let Some(SessionObservation::History { cursor, record }) = stream.next().await else {
            panic!("missing turn cut")
        };
        assert_eq!(
            record.event,
            TranscriptEvent::TurnBaseline {
                open_turn_id: expected.map(str::to_owned)
            }
        );
        assert!(
            matches!(stream.next().await,Some(SessionObservation::SnapshotEnd(cut)) if cut==cursor)
        );
        if expected.is_some() {
            source
                .append_event(
                    1,
                    TranscriptEvent::TurnActivity {
                        turn_id: "external".into(),
                        activity: TurnActivity::Ended,
                    },
                )
                .unwrap();
            assert!(
                matches!(stream.next().await,Some(SessionObservation::Live {record,..}) if matches!(record.event, TranscriptEvent::TurnActivity{activity:TurnActivity::Ended,..}))
            );
        }
    }
}
