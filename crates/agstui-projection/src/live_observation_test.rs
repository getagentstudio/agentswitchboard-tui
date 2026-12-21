use super::*;
use crate::{ProjectedItem, fixtures::*};
use agentstudio_gateway_contract::observation_records::{
    OrderedRecord, TurnLostReason, TurnOutcome,
};
use agentstudio_gateway_contract::session_read_wire::DecimalPosition;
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
        piece(
            json!({"kind":"openText","ordinal":2,"partRevision":1,"itemId":"i5","partId":"p","text":bounded("old")}),
        ),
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
    let (mut p, ticket, _) =
        SessionProjection::open(target(), 1, ProjectionLimits::default()).unwrap();
    assert_eq!(
        p.apply_observation(1, live(user(2, "hi"))),
        Ok(ObservationDelta::Ignored)
    );
    assert!(p.messages().is_empty());
    assert_eq!(p.in_flight(), Some(&ticket));
    p.publish(ticket, reply(users(1, 1))).unwrap();
    assert_eq!(positions(&p), [1, 2]);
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

fn positions(p: &SessionProjection) -> Vec<u64> {
    p.messages().iter().map(|m| m.position.0).collect()
}

#[test]
fn fresh_cut_survives_streaming_live_pieces_and_replays_newer_live_items() {
    let mut p = loaded(ProjectionLimits::default(), users(4, 5));
    p.apply_observation(1, open_text("i5", "a")).unwrap();
    let (ticket, _) = p.refresh_newest();
    for event in [
        addition("i5", 2, 1, "b"),
        open_text("i5", "ab"),
        live(user(101, "newer")),
    ] {
        assert_eq!(p.apply_observation(1, event), Ok(ObservationDelta::Ignored));
        assert_eq!(p.in_flight(), Some(&ticket));
        assert_eq!(p.live_parts().len(), 0);
        assert_eq!(positions(&p), [4, 5]);
    }
    let mut cut = users(99, 100);
    cut.as_of = SessionPosition::SavedHistory {
        history_id: "h".into(),
        event: DecimalPosition(100),
    };
    let delta = p.publish(ticket, reply(cut)).unwrap();
    assert_eq!(positions(&p), [99, 100, 101]);
    assert!(matches!(delta,WindowDelta::Replaced{retained,..} if retained==p.retained()));
    assert!(!p.needs_fresh_cut());
    let chunk = addition("i5", 2, 2, "c");
    assert_eq!(p.apply_observation(1, chunk), Ok(ObservationDelta::Ignored));
    assert!(!p.needs_fresh_cut());
    assert!(p.request_older().is_some());
    p.apply_observation(1, live(user(102, "next"))).unwrap();
    assert_eq!(positions(&p), [99, 100, 101, 102]);
}

#[test]
fn failed_or_cancelled_fresh_cut_preserves_needs_fresh_cut() {
    for failure in 0..5 {
        let mut p = loaded(ProjectionLimits::default(), users(4, 5));
        p.apply_observation(1, gap()).unwrap();
        let (ticket, _) = match failure {
            0 | 4 => p.refresh_newest(),
            3 => p.request_newest_through_hit(hit(5)),
            _ => p.request_around(hit(5)),
        };
        assert!(p.needs_fresh_cut());
        assert_eq!(
            p.apply_observation(1, live(user(7, "queued"))),
            Ok(ObservationDelta::Ignored)
        );
        match failure {
            0 => assert!(p.cancel_in_flight(ticket)),
            1 => assert!(matches!(
                p.fail_in_flight(ticket, "offline".into()),
                WindowDelta::Notice(ProjectionNotice::TransportFailed { .. })
            )),
            _ => {
                let notice = match failure {
                    2 => ReadPageReply::HitExpired { target: target() },
                    3 => ReadPageReply::HitTooDeep {
                        target: target(),
                        limit: 600,
                    },
                    _ => ReadPageReply::MessageTooLarge {
                        target: target(),
                        needed_bytes: 500,
                        limit_bytes: 400,
                    },
                };
                assert!(matches!(
                    p.publish(ticket, notice),
                    Ok(WindowDelta::Notice(_))
                ));
            }
        }
        assert!(p.needs_fresh_cut() && p.in_flight().is_none());
        assert_eq!(
            p.apply_observation(1, live(user(8, "after gap"))),
            Ok(ObservationDelta::Ignored)
        );
        assert_eq!(positions(&p), [4, 5]);
        let (next, _) = p.refresh_newest();
        p.publish(next, reply(users(5, 6))).unwrap();
        assert_eq!(positions(&p), [5, 6]);
        assert!(!p.needs_fresh_cut());
    }
}

#[test]
fn gap_during_in_flight_fresh_cut_keeps_needs_fresh_cut_after_publish() {
    for event in [
        gap(),
        SessionObservation::History {
            cursor: cursor(),
            record: OrderedRecord {
                sequence: 8,
                event: TranscriptEvent::ResyncRequired { replay_epoch: 4 },
            },
        },
        SessionObservation::Ended(EndReason::StartAgain),
    ] {
        let mut p = loaded(ProjectionLimits::default(), users(4, 5));
        let (ticket, _) = p.refresh_newest();
        p.apply_observation(1, live(user(8, "pending"))).unwrap();
        p.apply_observation(1, event).unwrap();
        assert_eq!(p.in_flight(), Some(&ticket));
        assert!(p.needs_fresh_cut());
        p.apply_observation(1, live(user(9, "after gap"))).unwrap();
        assert!(matches!(
            p.publish(ticket, reply(users(6, 7))),
            Ok(WindowDelta::Replaced { .. })
        ));
        assert_eq!(positions(&p), [6, 7]);
        assert!(p.needs_fresh_cut() && p.request_older().is_none());
        assert_eq!(p.older(), &OlderEdge::Exhausted);
        let (clean, _) = p.refresh_newest();
        p.apply_observation(1, live(user(10, "next"))).unwrap();
        p.publish(clean, reply(users(8, 9))).unwrap();
        assert_eq!(positions(&p), [8, 9, 10]);
        assert!(!p.needs_fresh_cut());
    }
}

#[test]
fn text_addition_for_untracked_part_is_ignored_without_refresh_storm() {
    let limits = ProjectionLimits::new(4, 4096, 2, 4096, 600, 1024).unwrap();
    let mut p = loaded(limits, users(4, 5));
    let before = format!("{p:?}");
    for chunk in [
        addition("i5", 2, 1, "b"),
        addition("i5", 2, 2, &"c".repeat(1025)),
    ] {
        assert_eq!(p.apply_observation(1, chunk), Ok(ObservationDelta::Ignored));
        assert!(!p.needs_fresh_cut());
        assert_eq!(format!("{p:?}"), before);
    }
}

#[test]
fn replay_at_capacity_evicts_oldest_and_retires_pin() {
    let limits = ProjectionLimits::new(2, 4096, 2, 4096, 600, 1024).unwrap();
    let mut p = loaded(limits, users(3, 4));
    let (ticket, _) = p.request_newest_through_hit(hit(5));
    p.apply_observation(1, live(user(7, "one"))).unwrap();
    p.apply_observation(1, live(user(8, "two"))).unwrap();
    assert_eq!(positions(&p), [3, 4]);
    let delta = p.publish(ticket, reply(users(5, 6))).unwrap();
    assert_eq!(positions(&p), [7, 8]);
    assert!(matches!(delta,WindowDelta::Replaced{retained,..} if retained==p.retained()));
    assert_eq!(
        p.older(),
        &OlderEdge::LiveEvicted {
            oldest_retained: DecimalPosition(7)
        }
    );
    assert!(!p.needs_fresh_cut() && p.request_older().is_none());
}

#[test]
fn replay_overflow_discards_the_entire_queue_and_requires_another_cut() {
    for byte_overflow in [false, true] {
        let limits = ProjectionLimits::new(2, 1024, 2, 1024, 600, 1024).unwrap();
        let (mut p, ticket, _) = SessionProjection::open(target(), 1, limits).unwrap();
        let payload = if byte_overflow {
            "x".repeat(450)
        } else {
            "x".into()
        };
        let last = if byte_overflow { 8 } else { 9 };
        for order in 7..=last {
            assert_eq!(
                p.apply_observation(1, live(user(order, &payload))),
                Ok(ObservationDelta::Ignored)
            );
        }
        assert!(matches!(
            p.publish(ticket, reply(users(5, 6))),
            Ok(WindowDelta::Replaced { .. })
        ));
        assert!(p.needs_fresh_cut() && p.request_older().is_none());
        assert_eq!(p.older(), &OlderEdge::Exhausted);
        assert_eq!(positions(&p), [5, 6]);
    }
}

#[test]
fn replay_skips_old_and_duplicate_records_but_updates_retained_groups() {
    let mut p = loaded(ProjectionLimits::default(), users(1, 2));
    let (ticket, _) = p.refresh_newest();
    let first = assistant(5, 5, json!({"kind":"message","text":bounded("original")}));
    for item in [
        user(2, "old"),
        first.clone(),
        assistant(5, 5, json!({"kind":"message","text":bounded("revision")})),
        tool(6, 5, "cmd"),
        usage(7),
    ] {
        assert_eq!(
            p.apply_observation(1, live(item)),
            Ok(ObservationDelta::Ignored)
        );
    }
    p.publish(ticket, reply(page(5, vec![single(first)])))
        .unwrap();
    assert_eq!(positions(&p), [5]);
    assert!(
        matches!(p.messages()[0].items.as_slice(),[ProjectedItem::AssistantMessage{text,..},ProjectedItem::ToolCall(_),ProjectedItem::Usage{..}] if text.text.as_str()=="revision")
    );
    assert!(!p.needs_fresh_cut());
}

#[test]
fn replay_missing_or_oversized_message_stops_before_later_additions() {
    let limits = ProjectionLimits::new(5, 1024, 2, 1024, 600, 1024).unwrap();
    for change in [
        user(5, "hole"),
        assistant(
            7,
            6,
            json!({"kind":"message","text":bounded(&"x".repeat(550))}),
        ),
    ] {
        let (mut p, ticket, _) = SessionProjection::open(target(), 1, limits).unwrap();
        let later = user(9, "late");
        let size = change.byte_len();
        assert!(size + later.byte_len() <= limits.max_retained_bytes());
        p.apply_observation(1, live(change)).unwrap();
        p.apply_observation(1, live(later)).unwrap();
        let group = assistant(
            6,
            6,
            json!({"kind":"message","text":bounded(&"a".repeat(400))}),
        );
        if size > 550 {
            assert!(size + group.byte_len() > limits.max_retained_bytes());
        }
        p.publish(
            ticket,
            reply(page(4, vec![single(user(4, "a")), single(group)])),
        )
        .unwrap();
        assert!(p.needs_fresh_cut() && p.request_older().is_none());
        assert_eq!(positions(&p), [4, 6]);
    }
}

#[test]
fn around_and_newest_trimmed_cuts_never_replay_into_the_scroll_window() {
    for around in [true, false] {
        let limits = ProjectionLimits::new(2, 4096, 2, 4096, 600, 1024).unwrap();
        let mut p = loaded(limits, users(1, 2));
        let (ticket, _) = if around {
            p.request_around(hit(4))
        } else {
            p.request_newest_through_hit(hit(4))
        };
        p.apply_observation(1, live(user(4, "different"))).unwrap();
        p.apply_observation(1, live(user(7, "later"))).unwrap();
        p.publish(ticket, reply(users(4, if around { 5 } else { 6 })))
            .unwrap();
        assert_eq!(positions(&p), [4, 5]);
        assert!(
            matches!(&p.messages()[0].items[0],ProjectedItem::UserMessage{text,..} if text.text.as_str()=="hello")
        );
        assert_eq!(p.newer_trimmed(), !around);
    }
}

#[test]
fn fresh_queue_is_scoped_to_the_ticket_and_dropped_on_error_or_revocation() {
    let mut p = loaded(ProjectionLimits::default(), users(1, 2));
    let (old, _) = p.refresh_newest();
    p.apply_observation(1, live(user(7, "old"))).unwrap();
    let (current, _) = p.refresh_newest();
    p.apply_observation(1, live(user(5, "current"))).unwrap();
    assert_eq!(
        p.publish(old, reply(users(3, 4))),
        Ok(WindowDelta::IgnoredStale)
    );
    p.publish(current, reply(users(3, 4))).unwrap();
    assert_eq!(positions(&p), [3, 4, 5]);
    let (invalid, _) = p.refresh_newest();
    p.apply_observation(1, live(user(8, "discard"))).unwrap();
    assert!(matches!(
        p.publish(
            invalid.clone(),
            reply(page(1, vec![single(raw(json!({})))]))
        ),
        Err(PublishError::InvalidPage(_))
    ));
    assert_eq!(positions(&p), [3, 4, 5]);
    assert!(p.needs_fresh_cut());
    assert_eq!(p.in_flight(), Some(&invalid));
    assert!(!p.pending.as_ref().unwrap().has_unpublished_events());
    assert!(p.cancel_in_flight(invalid));
    let (ticket, _) = p.refresh_newest();
    p.apply_observation(1, live(user(9, "pending"))).unwrap();
    assert!(p.pending.as_ref().unwrap().has_unpublished_events());
    p.apply_observation(1, SessionObservation::Ended(EndReason::NotAdmitted))
        .unwrap();
    assert!(p.revoked() && p.in_flight().is_none() && p.messages().is_empty());
    assert_eq!(
        p.publish(ticket, reply(users(7, 8))),
        Ok(WindowDelta::IgnoredStale)
    );
}

#[test]
fn abandoning_a_clean_cut_with_unpublished_saved_events_requires_recovery() {
    let mut p = loaded(ProjectionLimits::default(), users(1, 2));
    let (ticket, _) = p.refresh_newest();
    let turn = SessionObservation::Live {
        cursor: cursor(),
        record: OrderedRecord {
            sequence: 8,
            event: TranscriptEvent::TurnStarted {
                turn_id: "turn".into(),
                input_id: "input".into(),
            },
        },
    };
    p.apply_observation(1, turn).unwrap();
    assert_eq!(p.running_turn_id(), Some("turn"));
    p.apply_observation(1, live(user(3, "deferred"))).unwrap();
    assert!(p.cancel_in_flight(ticket));
    assert!(p.needs_fresh_cut());
    assert_eq!(
        p.apply_observation(1, live(user(4, "later"))),
        Ok(ObservationDelta::Ignored)
    );
    assert_eq!(positions(&p), [1, 2]);
}
