use super::*;
use crate::{ProjectedItem, fixtures::*};
use agentstudio_gateway_contract::observation_records::{
    OrderedRecord, TurnLostReason, TurnOutcome,
};
use serde_json::json;

#[test]
fn eviction_cancels_in_flight_older_on_both_append_and_update() {
    for growth in [false, true] {
        let initial = users(4, 5);
        let bytes = initial
            .messages
            .iter()
            .flat_map(|g| &g.items)
            .map(|i| i.byte_len())
            .sum::<usize>();
        let cap = if growth { bytes } else { 4096 };
        let limits =
            ProjectionLimits::new(2, cap, 2, u32::try_from(cap).unwrap(), 600, 1024).unwrap();
        let mut p = loaded(limits, initial);
        let (ticket, _) = p.request_older().unwrap();
        let order = if growth { 5 } else { 6 };
        assert!(matches!(
            p.apply_observation(1, live(user(order, "longer"))),
            Ok(ObservationDelta::ItemApplied {
                evicted_oldest_count: 1,
                ..
            })
        ));
        assert_eq!(
            p.older(),
            &OlderEdge::LiveEvicted {
                oldest_retained: DecimalPosition(5)
            }
        );
        assert!(p.in_flight().is_none() && p.pin_id().is_none() && p.request_older().is_none());
        let before = format!("{p:?}");
        assert_eq!(
            p.publish(ticket, reply(users(2, 3))),
            Ok(WindowDelta::IgnoredStale)
        );
        assert_eq!(before, format!("{p:?}"));
    }
}
#[test]
fn live_join_sorts_items_replaces_wire_charge_and_absorbs_usage() {
    let first = assistant(8, 5, json!({"kind":"message","text":bounded("first")}));
    let mut p = loaded(ProjectionLimits::default(), page(8, vec![single(first)]));
    p.apply_observation(1, open_text("i8", "live")).unwrap();
    let replacement = assistant(8, 5, json!({"kind":"message","text":bounded("edited")}));
    let added = assistant(9, 5, json!({"kind":"thinking","text":bounded("next")}));
    let last = tool(10, 5, "cmd");
    let reading = usage(11);
    let bytes = replacement.byte_len() + added.byte_len() + last.byte_len() + reading.byte_len();
    for item in [replacement, last, added, reading] {
        assert!(matches!(
            p.apply_observation(1, live(item)),
            Ok(ObservationDelta::ItemApplied {
                evicted_oldest_count: 0,
                ..
            })
        ));
    }
    assert_eq!(p.retained_bytes(), bytes);
    assert_eq!(p.messages().len(), 1);
    assert_eq!(p.live_parts().len(), 0);
    let items = &p.messages()[0].items;
    assert_eq!(
        items.iter().map(ProjectedItem::item_id).collect::<Vec<_>>(),
        ["i8", "i9", "i10", "i11"]
    );
    assert!(
        matches!(&items[0],ProjectedItem::AssistantMessage{text,..} if text.text.as_str()=="edited")
    );
}
#[test]
fn missing_inside_range_requires_a_cut_but_old_items_do_not() {
    let mut p = loaded(
        ProjectionLimits::default(),
        page(4, vec![single(user(4, "a")), single(user(6, "b"))]),
    );
    assert_eq!(
        p.apply_observation(1, live(user(3, "old"))),
        Ok(ObservationDelta::Ignored)
    );
    p.apply_observation(1, open_text("i6", "live")).unwrap();
    assert!(p.request_older().is_some());
    assert_eq!(
        p.apply_observation(1, live(user(5, "hole"))),
        Ok(ObservationDelta::NeedsFreshCut {
            reason: "in-range live item absent from window"
        })
    );
    assert!(p.needs_fresh_cut() && p.request_older().is_none() && p.in_flight().is_none());
    assert_eq!(p.live_parts().len(), 0);
    assert_eq!(p.messages().len(), 2);
}
#[test]
fn raw_offsets_and_split_escape_state_are_independent_of_the_saved_cursor() {
    let mut p = loaded(ProjectionLimits::default(), users(4, 5));
    p.apply_observation(1, SessionObservation::SnapshotEnd(cursor()))
        .unwrap();
    let saved = p.messages().to_vec();
    for event in [open_text("i5", "é\x1b["), addition("i5", 2, 4, "31m中")] {
        assert_eq!(
            p.apply_observation(1, event),
            Ok(ObservationDelta::LivePieceUpdated {
                item_id: "i5".into(),
                part_id: "p".into()
            })
        );
    }
    let part = p.live_parts().next().unwrap();
    assert_eq!(part.text.as_str(), "é中");
    assert_eq!(part.raw_byte_len, 10);
    assert_eq!(p.cursor(), Some(cursor()));
    assert_eq!(p.messages(), saved);
    p.refresh_newest();
    assert_eq!(p.live_parts().len(), 0);
}
#[test]
fn revision_offset_aggregate_budget_and_gap_invalidate_overlays() {
    for event in [
        addition("i5", 3, 2, "x"),
        addition("i5", 2, 1, "x"),
        addition("i5", 2, 2, &"x".repeat(1023)),
        open_text("i6", &"x".repeat(1023)),
        gap(),
    ] {
        let limits = ProjectionLimits::new(4, 4096, 2, 4096, 600, 1024).unwrap();
        let mut p = loaded(limits, users(4, 5));
        p.apply_observation(1, open_text("i5", "é")).unwrap();
        assert_eq!(p.live_parts().len(), 1);
        assert!(matches!(
            p.apply_observation(1, event),
            Ok(ObservationDelta::NeedsFreshCut { .. })
        ));
        assert!(p.needs_fresh_cut() && p.request_older().is_none());
        assert_eq!(p.live_parts().len(), 0);
        assert_eq!(p.messages().len(), 2);
    }
}
#[test]
fn turn_and_resync_follow_history_and_live_records() {
    let (mut p, _, _) = SessionProjection::open(target(), 1, ProjectionLimits::default()).unwrap();
    assert_eq!(
        p.apply_observation(1, live(user(1, "hi"))),
        Ok(ObservationDelta::NeedsFreshCut {
            reason: "live item before initial cut"
        })
    );
    let (ticket, _) = p.refresh_newest();
    p.publish(ticket, reply(users(1, 1))).unwrap();
    let history = |event| SessionObservation::History {
        cursor: cursor(),
        record: OrderedRecord { sequence: 8, event },
    };
    p.apply_observation(
        1,
        history(TranscriptEvent::TurnStarted {
            turn_id: "t".into(),
            input_id: "x".into(),
        }),
    )
    .unwrap();
    assert_eq!(p.running_turn_id(), Some("t"));
    p.apply_observation(
        1,
        history(TranscriptEvent::TurnEnded {
            turn_id: "t".into(),
            outcome: TurnOutcome::Lost {
                reason: TurnLostReason::ProviderRetired,
            },
        }),
    )
    .unwrap();
    assert!(p.running_turn_id().is_none());
    p.apply_observation(1, open_text("i1", "x")).unwrap();
    assert!(matches!(
        p.apply_observation(
            1,
            history(TranscriptEvent::ResyncRequired { replay_epoch: 2 })
        ),
        Ok(ObservationDelta::NeedsFreshCut { .. })
    ));
    assert_eq!(p.live_parts().len(), 0);
}
#[test]
fn end_dispositions_preserve_saved_rows_except_irreversible_revocation() {
    for (reason, action) in [
        (EndReason::Continue, StreamEndAction::ReconnectFromCursor),
        (EndReason::StartAgain, StreamEndAction::ReloadNewest),
        (EndReason::Lost, StreamEndAction::LinkLost),
        (EndReason::NotAdmitted, StreamEndAction::RevokedCleared),
        (EndReason::Completed, StreamEndAction::Stopped),
        (EndReason::Cancelled, StreamEndAction::Stopped),
        (EndReason::Closed, StreamEndAction::Stopped),
        (EndReason::Stop, StreamEndAction::Stopped),
    ] {
        let mut p = loaded(ProjectionLimits::default(), users(3, 4));
        let (ticket, _) = p.request_older().unwrap();
        p.apply_observation(1, open_text("i4", "x")).unwrap();
        assert_eq!(
            p.apply_observation(1, SessionObservation::Ended(reason)),
            Ok(ObservationDelta::StreamEnded { reason, action })
        );
        assert_eq!(p.live_parts().len(), 0);
        assert_eq!(p.revoked(), reason == EndReason::NotAdmitted);
        assert_eq!(p.needs_fresh_cut(), reason == EndReason::StartAgain);
        if p.revoked() {
            assert_eq!(p.retained_bytes(), 0);
            assert!(
                p.in_flight().is_none() && p.messages().is_empty() && p.request_older().is_none()
            );
            assert_eq!(
                p.publish(ticket, reply(users(1, 2))),
                Ok(WindowDelta::IgnoredStale)
            );
            let (fresh, _) = p.refresh_newest();
            assert_eq!(
                p.publish(fresh, reply(users(1, 2))),
                Ok(WindowDelta::IgnoredStale)
            );
            assert_eq!(
                p.apply_observation(1, open_text("i4", "late")),
                Ok(ObservationDelta::Ignored)
            );
        } else {
            assert_eq!(p.messages().len(), 2);
        }
        assert_eq!(p.detach(), target());
    }
}

#[test]
fn regrouped_item_cannot_steal_another_groups_wire_charge() {
    let body = json!({"kind":"message","text":bounded("a")});
    let mut p = loaded(
        ProjectionLimits::default(),
        page(
            1,
            vec![
                single(assistant(1, 1, body.clone())),
                single(assistant(2, 2, body.clone())),
            ],
        ),
    );
    let before = format!("{p:?}");
    assert!(matches!(
        p.apply_observation(1, live(assistant(2, 1, body))),
        Err(PublishError::InvalidPage(_))
    ));
    assert_eq!(format!("{p:?}"), before);
}
