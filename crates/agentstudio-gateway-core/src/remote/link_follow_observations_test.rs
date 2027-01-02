use agentstudio_link_core::PeerIdentityNotCurrent;
use agentstudio_link_wire::{ConnectionNumber, EventNumber, TicketRefusalReason};

use super::*;

const FOLLOW_FIXTURES: &str = include_str!(
    "../../../agentstudio-gateway-contract/contract/router-read-contract/FollowFrame.fixtures.json"
);

#[derive(Deserialize)]
struct Examples {
    examples: Vec<Example>,
}

#[derive(Deserialize)]
struct Example {
    name: String,
    value: Box<RawValue>,
}

/// One Router follow frame fixture, by name, exactly as the Router wrote it.
fn fixture(name: &str) -> String {
    let examples: Examples = serde_json::from_str(FOLLOW_FIXTURES).unwrap();
    let example = examples
        .examples
        .into_iter()
        .find(|example| example.name == name)
        .unwrap();
    example.value.get().to_owned()
}

fn frame(text: &str) -> RouterFrame {
    RouterFrame::new(text.as_bytes().to_vec()).unwrap()
}

fn item(text: &str) -> RawRouterItem {
    RawRouterItem::from_raw(RawValue::from_string(text.to_owned()).unwrap())
}

/// The item a saved-event fixture holds, as the Router's bytes.
fn item_in(event: &str) -> String {
    let value: serde_json::Value = serde_json::from_str(event).unwrap();
    serde_json::to_string(&value["record"]["payload"]["item"]).unwrap()
}

fn ending(output: GatewayOutput) -> EndReason {
    let mut cursor = ObservationCursor::new(2);
    match follow_step(output, &mut cursor) {
        FollowStep::End(reason) => reason,
        other => panic!("an ending, got {other:?}"),
    }
}

#[test]
fn the_newest_page_is_the_history_and_its_cut_follows_the_last_item() {
    // Arrange
    let mut cursor = ObservationCursor::new(2);
    let mut empty = ObservationCursor::new(2);

    // Act
    let history = history_observations(
        vec![item(r#"{"id":"a"}"#), item(r#"{"id":"b"}"#)],
        Some("turn-a".into()),
        &mut cursor,
    );
    let nothing = history_observations(Vec::new(), None, &mut empty);

    // Assert
    let sequences: Vec<(u64, u64)> = history
        .iter()
        .map(|observation| match observation {
            SessionObservation::History { cursor, record } => {
                assert_eq!(cursor.sequence, record.sequence);
                (cursor.epoch, cursor.sequence)
            }
            SessionObservation::SnapshotEnd(cut) => (cut.epoch, cut.sequence),
            other => panic!("history or its cut, got {other:?}"),
        })
        .collect();
    assert_eq!(sequences, vec![(2, 1), (2, 2), (2, 3), (2, 3)]);
    assert!(matches!(
        nothing.as_slice(),
        [
            SessionObservation::History {
                record: OrderedRecord {
                    event: TranscriptEvent::TurnBaseline { open_turn_id: None },
                    ..
                },
                ..
            },
            SessionObservation::SnapshotEnd(Cursor {
                epoch: 2,
                sequence: 1
            })
        ]
    ));
}

#[test]
fn a_saved_live_event_is_its_items_exact_bytes_after_the_history() {
    // Arrange
    let event = fixture("saved-event");
    let mut cursor = ObservationCursor::new(2);
    let _ = history_observations(vec![item(r#"{"id":"a"}"#)], None, &mut cursor);

    // Act
    let step = follow_step(
        GatewayOutput::LiveEvent {
            event: EventNumber(42),
            frame: frame(&event),
        },
        &mut cursor,
    );

    // Assert
    let FollowStep::Show(SessionObservation::Live { cursor: at, record }) = step else {
        panic!("a live record, got {step:?}");
    };
    assert_eq!((at.epoch, at.sequence, record.sequence), (2, 3, 3));
    let TranscriptEvent::SessionItem { item } = record.event else {
        panic!("the saved item");
    };
    assert_eq!(item.as_str(), item_in(&event));
}

#[test]
fn live_text_pieces_are_the_routers_frames_and_move_no_cursor() {
    // Arrange
    let mut cursor = ObservationCursor::new(2);
    let before = cursor;

    for name in ["open-text", "text-addition"] {
        let sent = fixture(name);

        // Act
        let step = follow_step(
            GatewayOutput::LivePiece {
                frame: frame(&sent),
            },
            &mut cursor,
        );

        // Assert
        let FollowStep::Show(SessionObservation::LivePiece { frame }) = step else {
            panic!("a live piece, got {step:?}");
        };
        assert_eq!(frame.as_str(), sent, "{name}");
        assert_eq!(cursor, before, "{name} moved the cursor");
    }
}

#[test]
fn every_way_a_follow_ends_reaches_the_screen_as_its_own_ending() {
    let connection = ConnectionNumber(3);
    assert!(matches!(
        follow_step(
            GatewayOutput::WorkspaceTicketRefused {
                connection,
                reason: TicketRefusalReason::AuthorityUnavailable
            },
            &mut ObservationCursor::new(2)
        ),
        FollowStep::Nothing
    ));

    let endings = [
        ending(GatewayOutput::FollowEnded(FollowEnd::Continue)),
        ending(GatewayOutput::FollowEnded(FollowEnd::StartAgain)),
        ending(GatewayOutput::FollowEnded(FollowEnd::Stop)),
        ending(GatewayOutput::FollowEnded(FollowEnd::NotAdmitted)),
        ending(GatewayOutput::ConnectionLost { connection }),
    ];

    assert_eq!(
        endings,
        [
            EndReason::Continue,
            EndReason::StartAgain,
            EndReason::Stop,
            EndReason::NotAdmitted,
            EndReason::Lost,
        ]
    );
}

#[test]
fn a_link_that_fails_is_lost_and_a_refused_ticket_is_not_admitted() {
    let connection = ConnectionNumber(3);

    assert_eq!(
        ending(GatewayOutput::Follow(FollowEffect::Ended(
            FollowTerminal::OpeningFailed
        ))),
        EndReason::Lost
    );
    assert_eq!(
        ending(GatewayOutput::PeerIdentityNotCurrent {
            connection,
            reason: PeerIdentityNotCurrent::FeedNotReady,
        }),
        EndReason::Lost
    );
    assert_eq!(
        ending(GatewayOutput::WorkspaceTicketRefused {
            connection,
            reason: TicketRefusalReason::RevokedOrStaleFence,
        }),
        EndReason::NotAdmitted
    );
    assert_eq!(
        ending(GatewayOutput::Follow(FollowEffect::Ended(
            FollowTerminal::Ended(FollowEnd::NotAdmitted)
        ))),
        EndReason::NotAdmitted
    );
}

#[test]
fn a_repair_the_link_makes_itself_shows_nothing() {
    let mut cursor = ObservationCursor::new(2);

    for output in [
        GatewayOutput::Follow(FollowEffect::RereadStretch {
            after: EventNumber(4),
        }),
        GatewayOutput::Follow(FollowEffect::NeedBaseline),
        GatewayOutput::Follow(FollowEffect::Dropped),
    ] {
        assert!(matches!(
            follow_step(output, &mut cursor),
            FollowStep::Nothing
        ));
    }
    assert_eq!(cursor, ObservationCursor::new(2));
}

#[test]
fn a_384_kib_item_on_the_live_follow_arrives_whole() {
    // Arrange: the saved-event fixture with its item's text grown so the item is 384 KiB.
    let event = fixture("saved-event");
    let item = item_in(&event);
    let padding = 384 * 1024 - item.len();
    let grown = event.replace(
        "deploy failed",
        &format!("deploy failed{}", "x".repeat(padding)),
    );
    let mut cursor = ObservationCursor::new(2);

    // Act
    let step = follow_step(
        GatewayOutput::LiveEvent {
            event: EventNumber(42),
            frame: frame(&grown),
        },
        &mut cursor,
    );

    // Assert
    let FollowStep::Show(SessionObservation::Live { record, .. }) = step else {
        panic!("a live record, got {step:?}");
    };
    let TranscriptEvent::SessionItem { item } = record.event else {
        panic!("the saved item");
    };
    assert_eq!(item.byte_len(), 384 * 1024);
    assert_eq!(item.as_str(), item_in(&grown));
}

#[test]
fn a_saved_event_the_gateway_cannot_read_starts_the_screen_again() {
    let mut cursor = ObservationCursor::new(2);

    let step = follow_step(
        GatewayOutput::LiveEvent {
            event: EventNumber(42),
            frame: frame(r#"{"kind":"event","record":{"payload":{"kind":"note"}}}"#),
        },
        &mut cursor,
    );

    assert!(matches!(step, FollowStep::End(EndReason::StartAgain)));
    assert_eq!(cursor, ObservationCursor::new(2));
}

/// The saved-event fixture with its record's payload replaced by `payload`, as the Router's
/// bytes.
fn saved_event_with_payload(payload: &str) -> String {
    let mut event: serde_json::Value = serde_json::from_str(&fixture("saved-event")).unwrap();
    event["record"]["payload"] = serde_json::from_str(payload).unwrap();
    serde_json::to_string(&event).unwrap()
}

fn live_event(text: &str) -> GatewayOutput {
    GatewayOutput::LiveEvent {
        event: EventNumber(42),
        frame: frame(text),
    }
}

#[test]
fn redacted_and_non_queue_receipts_leave_the_next_item_first() {
    // Arrange: every saved event codex-router writes beside an item, as one live follow
    // carries them after a command is sent.
    let notices = [
        r#"{"kind":"receiptStep"}"#,
        r#"{"kind":"receiptStatus","status":{"state":"received"}}"#,
        r#"{"kind":"receiptStatus","status":{"state":"placed"}}"#,
        r#"{"kind":"receiptStatus","status":{"state":"seenAtAgent"}}"#,
    ];
    let item_event = fixture("saved-event");
    let mut cursor = ObservationCursor::new(2);

    // Act
    let notice_steps: Vec<FollowStep> = notices
        .iter()
        .map(|payload| follow_step(live_event(&saved_event_with_payload(payload)), &mut cursor))
        .collect();
    let cursor_after_notices = cursor;
    let item_step = follow_step(live_event(&item_event), &mut cursor);

    // Assert
    for (payload, step) in notices.iter().zip(&notice_steps) {
        assert!(
            matches!(step, FollowStep::Nothing),
            "{payload} gave {step:?}"
        );
    }
    assert_eq!(cursor_after_notices, ObservationCursor::new(2));
    let FollowStep::Show(SessionObservation::Live { cursor: at, record }) = item_step else {
        panic!("a live record, got {item_step:?}");
    };
    assert_eq!((at.epoch, at.sequence, record.sequence), (2, 1, 1));
    let TranscriptEvent::SessionItem { item } = record.event else {
        panic!("the saved item");
    };
    assert_eq!(item.as_str(), item_in(&item_event));
}

#[test]
fn a_saved_event_without_what_its_kind_needs_starts_the_screen_again() {
    // Arrange: unknown kinds, kinds missing their required field, a field of the wrong
    // shape, and bytes that are not JSON.
    let mut unreadable: Vec<String> = [
        r#"{"kind":"note"}"#,
        r#"{"title":"no kind"}"#,
        r#"{"kind":"item"}"#,
        r#"{"kind":"item","item":null}"#,
        r#"{"kind":"titleChanged"}"#,
        r#"{"kind":"titleChanged","title":7}"#,
        r#"{"kind":"receiptStatus"}"#,
        r#"{"kind":"receiptStatus","status":"placed"}"#,
    ]
    .iter()
    .map(|payload| saved_event_with_payload(payload))
    .collect();
    unreadable.push(r#"{"kind":"event","record":{"payload":"#.to_owned());

    for text in unreadable {
        let mut cursor = ObservationCursor::new(2);

        // Act
        let step = follow_step(live_event(&text), &mut cursor);

        // Assert
        assert!(
            matches!(step, FollowStep::End(EndReason::StartAgain)),
            "{text} gave {step:?}"
        );
        assert_eq!(cursor, ObservationCursor::new(2), "{text} moved the cursor");
    }
}

#[test]
fn driving_receipts_refresh_the_queue_and_title_changes_cross_the_cut() {
    let mut cursor = ObservationCursor::new(2);
    for state in [
        "queued",
        "paused",
        "resumed",
        "claimed",
        "cancelled",
        "pulledBack",
        "expired",
        "retired",
    ] {
        let notice = serde_json::json!({"kind":"receiptStatus","status":{"state":state}});
        assert!(matches!(
            follow_step(
                live_event(&saved_event_with_payload(&notice.to_string())),
                &mut cursor
            ),
            FollowStep::RefreshQueue
        ));
    }
    let title = saved_event_with_payload(r#"{"kind":"titleChanged","title":"Deploy fix"}"#);
    assert!(
        matches!(follow_step(live_event(&title),&mut cursor),FollowStep::Show(SessionObservation::Live{record:OrderedRecord{sequence:1,event:TranscriptEvent::TitleChanged{title}},..}) if title=="Deploy fix")
    );
}

#[test]
fn named_receipts_publish_the_turn_and_its_activity() {
    for (state, activity) in [
        ("placed", TurnActivity::Running),
        ("seenAtAgent", TurnActivity::Running),
    ] {
        let payload = serde_json::json!({
            "kind": "receiptStatus", "status": {"state":state, "turnId":"turn-a"}
        });
        let frame = saved_event_with_payload(&payload.to_string());
        let mut cursor = ObservationCursor::new(2);
        let step = follow_step(live_event(&frame), &mut cursor);
        let FollowStep::Show(SessionObservation::Live { record, .. }) = step else {
            panic!("missing live turn activity for {state}: {step:?}");
        };
        assert_eq!(
            record.event,
            TranscriptEvent::TurnActivity {
                turn_id: "turn-a".into(),
                activity,
            },
            "{state}"
        );
    }
}

#[test]
fn waiting_hint_refreshes_without_advancing_the_cursor() {
    let mut cursor = ObservationCursor::new(2);
    let frame = RouterFrame::new(br#"{"kind":"waitingListChanged","ordinal":1}"#.to_vec()).unwrap();
    assert!(matches!(
        follow_step(GatewayOutput::LivePiece { frame }, &mut cursor),
        FollowStep::RefreshQueue
    ));
    assert_eq!(cursor, ObservationCursor::new(2));
}

#[test]
fn turn_boundaries_and_approval_hints_follow_the_saved_order() {
    use agentstudio_gateway_contract::observation_records::{TurnLostReason, TurnOutcome};
    let mut cursor = ObservationCursor::new(2);
    let mut read =
        |payload: &str| follow_step(live_event(&saved_event_with_payload(payload)), &mut cursor);
    assert!(matches!(
        read(r#"{"kind":"receiptStatus","status":{"state":"ended","turnId":"a"}}"#),
        FollowStep::Nothing
    ));
    for (index, (payload, expected)) in [
        (
            r#"{"kind":"turnChanged","turnId":"a","state":"running"}"#,
            TranscriptEvent::TurnActivity {
                turn_id: "a".into(),
                activity: TurnActivity::Running,
            },
        ),
        (
            r#"{"kind":"approvalsChanged","turnId":"a"}"#,
            TranscriptEvent::ApprovalsChanged,
        ),
        (
            r#"{"kind":"approvalsChanged"}"#,
            TranscriptEvent::ApprovalsChanged,
        ),
        (
            r#"{"kind":"turnChanged","turnId":"a","state":"ended"}"#,
            TranscriptEvent::TurnActivity {
                turn_id: "a".into(),
                activity: TurnActivity::Ended,
            },
        ),
        (
            r#"{"kind":"turnChanged","turnId":"b","state":"interrupted","outcome":"lost"}"#,
            TranscriptEvent::TurnEnded {
                turn_id: "b".into(),
                outcome: TurnOutcome::Lost {
                    reason: TurnLostReason::EndNotObservable,
                },
            },
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let FollowStep::Show(SessionObservation::Live { cursor, record }) = read(payload) else {
            panic!("missing {payload}")
        };
        assert_eq!(record.event, expected);
        assert_eq!(cursor.sequence, u64::try_from(index + 1).unwrap());
    }
    assert!(matches!(
        read(r#"{"kind":"turnChanged","state":"running"}"#),
        FollowStep::End(EndReason::StartAgain)
    ));
}

#[test]
fn a_follow_baseline_reports_open_and_idle_even_without_items() {
    let mut cursor = ObservationCursor::new(1);
    for turn in [Some("other"), None] {
        let mut raw = serde_json::json!({"kind":"baseline","ordinal":1,"historyId":"01890f2e-7b4c-7cc0-98c4-000000000004","asOf":"42","items":[]});
        if let Some(turn) = turn {
            raw["openTurnId"] = turn.into();
        }
        let output = GatewayOutput::LivePiece {
            frame: frame(&raw.to_string()),
        };
        let FollowStep::Show(SessionObservation::Live { record, .. }) =
            follow_step(output, &mut cursor)
        else {
            panic!("missing baseline {raw}")
        };
        assert_eq!(
            record.event,
            TranscriptEvent::TurnBaseline {
                open_turn_id: turn.map(str::to_owned)
            }
        );
    }
}

#[test]
fn account_state_is_a_saved_signal_with_the_original_label() {
    let event = frame(
        r#"{"kind":"event","record":{"payload":{"kind":"accountStateChanged","payload":{"currentProfileId":"green","currentLabel":"Demo green","switchState":{"kind":"idle"}}}}}"#,
    );
    let Some(SavedEvent::Signal(TranscriptEvent::AccountStateChanged { payload })) =
        saved_event(&event)
    else {
        panic!("missing account signal")
    };
    assert_eq!(payload.current_label.as_deref(), Some("Demo green"));
    assert_eq!(payload.current_profile_id.as_deref(), Some("green"));
}
