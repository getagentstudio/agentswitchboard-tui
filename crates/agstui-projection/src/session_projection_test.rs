use super::*;
use crate::fixtures::*;
use agentstudio_gateway_contract::session_read_wire::{
    DecimalPosition, HitMatch, StartAgainReason,
};

#[test]
fn target_validation_precedes_stale_check_and_matching_ticket_is_single_use() {
    let limits = ProjectionLimits::default();
    assert!(SessionProjection::open(target(), 0, limits).is_err());
    let (mut projection, first, args) = SessionProjection::open(target(), 5, limits).unwrap();
    assert_eq!(args.selector, PageSelector::Newest);
    assert_eq!(projection.in_flight(), Some(&first));
    assert!(projection.request_older().is_none());
    let (second, _) = projection.refresh_newest();
    assert!(second.epoch > first.epoch && second.sequence > first.sequence);
    let actual = SessionRef {
        session_id: "other".into(),
        ..target()
    };
    assert_eq!(
        projection.publish(
            first.clone(),
            ReadPageReply::HitExpired {
                target: actual.clone()
            }
        ),
        Err(PublishError::TargetMismatch {
            expected: Box::new(target()),
            actual: Box::new(actual)
        })
    );
    assert_eq!(
        projection.publish(first, reply(users(1, 1))),
        Ok(WindowDelta::IgnoredStale)
    );
    let mut wrong = second.clone();
    wrong.open_id = 4;
    assert_eq!(
        projection.publish(wrong, reply(users(1, 1))),
        Ok(WindowDelta::IgnoredStale)
    );
    projection
        .publish(second.clone(), reply(users(2, 2)))
        .unwrap();
    assert_eq!(
        projection.publish(second, reply(users(1, 1))),
        Ok(WindowDelta::IgnoredStale)
    );
    assert_eq!(projection.messages()[0].position, DecimalPosition(2));
}

#[test]
fn newest_rejects_both_requested_caps_before_replacement() {
    let limits = ProjectionLimits::new(8, 10000, 2, 600, 600, 1024).unwrap();
    let mut p = loaded(limits, users(4, 4));
    let (ticket, _) = p.refresh_newest();
    for page in [
        users(1, 3),
        page(1, vec![single(user(1, &"x".repeat(600)))]),
    ] {
        assert_eq!(
            p.publish(ticket.clone(), reply(page)),
            Err(PublishError::InvalidPage(
                "newest page exceeded requested limits"
            ))
        );
        assert_eq!(p.messages()[0].position, DecimalPosition(4));
    }
}
#[test]
fn around_is_unpinned_and_fresh_cut_supersedes_older() {
    let mut p = loaded(ProjectionLimits::default(), users(10, 12));
    let (older, _) = p.request_older().unwrap();
    let (ticket, args) = p.request_around(hit(5));
    assert_eq!(args.selector, PageSelector::Around { hit: hit(5) });
    assert_eq!((args.message_limit, args.max_bytes), (60, 1280 * 1024));
    assert!(p.request_older().is_none());
    assert_eq!(
        p.publish(older, reply(users(1, 9))),
        Ok(WindowDelta::IgnoredStale)
    );
    let mut around = users(4, 6);
    around.newer = PageEdge::More {
        from: DecimalPosition(6),
    };
    around.hit = Some(HitMatch::Changed);
    assert!(matches!(
        p.publish(ticket, reply(around)),
        Ok(WindowDelta::Replaced {
            hit_match: Some(HitMatch::Changed),
            ..
        })
    ));
    assert_eq!(
        p.older(),
        &OlderEdge::UnpinnedAround {
            from: DecimalPosition(4)
        }
    );
    assert!(p.request_older().is_none() && p.newer_trimmed());
}
#[test]
fn search_depth_six_hundred_keeps_hit_and_continuation() {
    let (mut p, _, _) = SessionProjection::open(target(), 1, ProjectionLimits::default()).unwrap();
    let (ticket, args) = p.request_newest_through_hit(hit(20));
    assert_eq!(
        args.selector,
        PageSelector::NewestThroughHit { hit: hit(20) }
    );
    assert_eq!((args.message_limit, args.max_bytes), (600, 1280 * 1024));
    let mut result = users(20, 619);
    result.hit_depth = Some(600);
    assert!(matches!(
        p.publish(ticket, reply(result)),
        Ok(WindowDelta::Replaced {
            evicted_newest_count: 200,
            hit_depth: Some(600),
            ..
        })
    ));
    assert_eq!(p.messages().len(), 400);
    assert_eq!(p.messages()[0].stable_id, "saved:h:item:i20");
    assert_eq!(p.messages()[399].position, DecimalPosition(419));
    assert!(p.newer_trimmed());
    assert_eq!(
        p.apply_observation(1, live(user(620, "new"))),
        Ok(ObservationDelta::UnseenNewerActivity)
    );
    assert_eq!(
        p.request_older().unwrap().1.selector,
        PageSelector::OlderThan {
            pin_id: "pin".into(),
            before: DecimalPosition(20)
        }
    );
}
#[test]
fn older_rejects_changed_pin_cut_and_overlapping_ranges_atomically() {
    let mut p = loaded(ProjectionLimits::default(), users(4, 5));
    let (ticket, _) = p.request_older().unwrap();
    assert_eq!(ticket.requested_pin.as_deref(), Some("pin"));
    assert!(p.request_older().is_none());
    let before = format!("{p:?}");
    let mut changed_pin = users(1, 3);
    changed_pin.pin_id = "other".into();
    let mut other_cut = users(1, 3);
    other_cut.as_of = SessionPosition::SavedHistory {
        history_id: "h".into(),
        event: DecimalPosition(101),
    };
    for page in [changed_pin, other_cut, users(3, 4), users(6, 7)] {
        assert!(matches!(
            p.publish(ticket.clone(), reply(page)),
            Err(PublishError::InvalidPage(_))
        ));
        assert_eq!(format!("{p:?}"), before);
    }
    let mut forged = ticket.clone();
    forged.requested_pin = None;
    assert_eq!(
        p.publish(forged, reply(users(1, 3))),
        Ok(WindowDelta::IgnoredStale)
    );
    assert!(matches!(
        p.publish(ticket, reply(users(1, 3))),
        Ok(WindowDelta::PrependedOlder { added_count: 3, .. })
    ));
    assert_eq!(p.older(), &OlderEdge::Exhausted);
}
#[test]
fn cancelled_and_failed_tickets_preserve_rows_and_cannot_clear_successors() {
    let mut p = loaded(ProjectionLimits::default(), users(4, 5));
    let saved = p.messages().to_vec();
    let (first, _) = p.request_older().unwrap();
    assert!(p.cancel_in_flight(first.clone()));
    let (second, _) = p.request_older().unwrap();
    assert!(!p.cancel_in_flight(first.clone()));
    assert_eq!(
        p.fail_in_flight(first, "lost".into()),
        WindowDelta::IgnoredStale
    );
    assert_eq!(
        p.fail_in_flight(second, "lost".into()),
        WindowDelta::Notice(ProjectionNotice::TransportFailed {
            cause: "lost".into()
        })
    );
    let (fresh, _) = p.refresh_newest();
    assert!(p.cancel_in_flight(fresh));
    assert!(p.request_older().is_none());
    assert_eq!(p.messages(), saved);
}
#[test]
fn too_large_blocks_retries_and_start_again_retires_pin() {
    let mut p = loaded(ProjectionLimits::default(), users(10, 11));
    let (older, _) = p.request_older().unwrap();
    let large = ReadPageReply::MessageTooLarge {
        target: target(),
        needed_bytes: 50,
        limit_bytes: 40,
    };
    assert_eq!(
        p.publish(older, large),
        Ok(WindowDelta::Notice(ProjectionNotice::MessageTooLarge {
            needed_bytes: 50,
            limit_bytes: 40
        }))
    );
    assert_eq!(
        p.older(),
        &OlderEdge::BlockedTooLarge {
            needed_bytes: 50,
            limit_bytes: 40
        }
    );
    assert!(p.request_older().is_none() && p.in_flight().is_none());
    let (fresh, _) = p.refresh_newest();
    p.publish(fresh, reply(users(10, 11))).unwrap();
    let (older, _) = p.request_older().unwrap();
    let reason = StartAgainReason::RangeDirty;
    assert_eq!(
        p.publish(
            older,
            ReadPageReply::StartAgain {
                target: target(),
                reason
            }
        ),
        Ok(WindowDelta::Notice(ProjectionNotice::StartAgain { reason }))
    );
    assert!(p.needs_fresh_cut() && p.request_older().is_none());
    assert_eq!(p.older(), &OlderEdge::Exhausted);
    assert_eq!(p.messages().len(), 2);
}

#[test]
fn overfull_around_never_trims_past_the_hit() {
    let limits = ProjectionLimits::new(2, 4096, 2, 4096, 600, 1024).unwrap();
    let (mut p, _, _) = SessionProjection::open(target(), 1, limits).unwrap();
    let (ticket, _) = p.request_around(hit(4));
    let mut result = users(1, 5);
    result.hit = Some(HitMatch::Unchanged);
    assert!(matches!(
        p.publish(ticket, reply(result)),
        Ok(WindowDelta::Replaced {
            evicted_newest_count: 1,
            ..
        })
    ));
    assert_eq!(
        p.messages()
            .iter()
            .map(|m| m.position.0)
            .collect::<Vec<_>>(),
        [3, 4]
    );
    assert!(p.newer_trimmed() && p.request_older().is_none());
    assert_eq!(
        p.older(),
        &OlderEdge::UnpinnedAround {
            from: DecimalPosition(3)
        }
    );
}

#[test]
fn only_a_clean_fresh_page_restores_approval_context_after_link_loss() {
    for reason in [
        EndReason::Lost,
        EndReason::Cancelled,
        EndReason::Closed,
        EndReason::Stop,
    ] {
        let (mut p, first, _) =
            SessionProjection::open(target(), 1, ProjectionLimits::default()).unwrap();
        assert!(p.approvals_fenced() && !p.observation_lost());
        p.publish(first, reply(users(3, 4))).unwrap();
        assert!(!p.approvals_fenced());
        let (older, _) = p.request_older().unwrap();
        p.apply_observation(1, SessionObservation::Ended(reason))
            .unwrap();
        assert!(p.observation_lost() && p.approvals_fenced() && !p.needs_fresh_cut());
        assert!(matches!(
            p.publish(older, reply(users(1, 2))).unwrap(),
            WindowDelta::PrependedOlder { .. }
        ));
        assert!(p.observation_lost() && p.approvals_fenced());
        let (fresh, _) = p.refresh_newest();
        p.publish(fresh, reply(users(4, 5))).unwrap();
        assert!(!p.observation_lost() && !p.approvals_fenced());
    }
}

#[test]
fn approval_fences_distinguish_finite_replay_from_revocation_and_discontinuity() {
    use agentstudio_gateway_contract::observation_records::OrderedRecord;
    for (obs, fenced) in [
        (SessionObservation::Ended(EndReason::Continue), false),
        (SessionObservation::Ended(EndReason::Completed), false),
        (SessionObservation::Ended(EndReason::NotAdmitted), true),
        (SessionObservation::Ended(EndReason::StartAgain), true),
        (gap(), true),
        (
            SessionObservation::Live {
                cursor: cursor(),
                record: OrderedRecord {
                    sequence: 8,
                    event: TranscriptEvent::ResyncRequired { replay_epoch: 2 },
                },
            },
            true,
        ),
    ] {
        let mut p = loaded(ProjectionLimits::default(), users(1, 1));
        p.apply_observation(1, obs).unwrap();
        assert_eq!(p.approvals_fenced(), fenced);
        assert!(!p.observation_lost());
    }
}

#[test]
fn refused_newest_needs_an_observed_cut_and_never_mints_a_page_position() {
    let refusal = || ReadPageReply::MessageTooLarge {
        target: target(),
        needed_bytes: 1_500_000,
        limit_bytes: 1_310_720,
    };
    for snapshot_first in [true, false] {
        let (mut projection, ticket, _) =
            SessionProjection::open(target(), 1, Default::default()).unwrap();
        let snapshot = || SessionObservation::SnapshotEnd(cursor());
        if snapshot_first {
            projection.apply_observation(1, snapshot()).unwrap();
        }
        projection.publish(ticket, refusal()).unwrap();
        assert!(projection.newest_too_large());
        assert_eq!(projection.approvals_fenced(), !snapshot_first);
        assert!(projection.as_of().is_none() && projection.request_older().is_none());
        if !snapshot_first {
            projection.apply_observation(1, snapshot()).unwrap();
        }
        assert!(!projection.approvals_fenced());
        projection
            .apply_observation(1, SessionObservation::Ended(EndReason::Lost))
            .unwrap();
        assert!(projection.observation_lost() && projection.approvals_fenced());
        let (again, _) = projection.refresh_newest();
        projection.publish(again, refusal()).unwrap();
        assert!(projection.approvals_fenced());
        projection
            .apply_observation(1, SessionObservation::Ended(EndReason::NotAdmitted))
            .unwrap();
        assert!(
            projection.revoked() && projection.approvals_fenced() && !projection.newest_too_large()
        );
    }
}

#[test]
fn newest_keeps_a_large_group_whole_and_preserves_it_across_a_larger_refusal() {
    let (mut projection, ticket, args) =
        SessionProjection::open(target(), 1, ProjectionLimits::default()).unwrap();
    let items = (1..=30)
        .map(|n| {
            assistant(
                n,
                1,
                serde_json::json!({"kind":"message","text":bounded(&"x".repeat(30*1024))}),
            )
        })
        .collect();
    let group = agentstudio_gateway_contract::session_read_wire::MessageGroup { items };
    projection
        .publish(ticket, reply(page(1, vec![group])))
        .unwrap();
    assert_eq!(projection.messages()[0].items.len(), 30);
    assert!(projection.retained_bytes() >= 900 * 1024);
    let (refresh, _) = projection.refresh_newest();
    let refusal = ReadPageReply::MessageTooLarge {
        target: target(),
        needed_bytes: 1_500_000,
        limit_bytes: args.max_bytes,
    };
    projection.publish(refresh, refusal).unwrap();
    assert!(projection.newest_too_large());
    assert_eq!(projection.messages()[0].items.len(), 30);
}
