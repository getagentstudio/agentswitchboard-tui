//! Public gateway DTOs drive the same attachment through paging, search and live follow.
use agentstudio_gateway_contract::{
    observation_records::{
        Cursor, OrderedRecord, RawRouterItem, SessionObservation, TranscriptEvent,
    },
    session_contract::{EndpointRef, SessionRef},
    session_read_wire::{
        AssembledPage, DecimalPosition, HitMatch, MessageGroup, PageEdge, PageSelector,
        ReadPageReply, SearchHitRef, SessionPosition,
    },
};
use agstui_projection::{
    ObservationDelta, OlderEdge, ProjectedItem, ProjectionLimits, SessionProjection, WindowDelta,
};
use serde_json::json;

#[test]
fn approval_members_keep_duplicate_names_and_nested_json_spelling() {
    use agstui_projection::approval_input_members;

    let raw = r#"{"z":"first\nline","z":1.00,"":{"n": 9007199254740993, "n":1E+2}}"#;
    let members = approval_input_members(raw).unwrap();
    assert_eq!(
        members,
        [
            ("z".to_owned(), "first\nline".into()),
            ("z".to_owned(), "1.00".into()),
            ("".to_owned(), r#"{"n": 9007199254740993, "n":1E+2}"#.into()),
        ]
    );
    assert_eq!(approval_input_members("{}"), Some(Vec::new()));
    for non_object in ["[1.0]", r#"{"z":1}trailing"#, "null"] {
        assert_eq!(approval_input_members(non_object), None);
    }
}

fn target() -> SessionRef {
    SessionRef {
        endpoint: EndpointRef {
            service_id: "00000000-0000-0000-0000-000000000001".into(),
            endpoint_id: "codex-local".into(),
        },
        session_id: "walk".into(),
    }
}
fn message(order: u64, text: &str) -> serde_json::Result<RawRouterItem> {
    let item = json!({"id":format!("m{order}"),"order":order.to_string(),"firstSeenAtMs":10,
        "body":{"kind":"user","body":{"kind":"message","sender":"reader","text":{"text":text,"cut":false}}}});
    serde_json::from_str(&item.to_string())
}
fn page(start: u64, end: u64, text: &str, depth: Option<u32>) -> serde_json::Result<ReadPageReply> {
    let messages = (start..=end)
        .map(|n| {
            Ok(MessageGroup {
                items: vec![message(n, text)?],
            })
        })
        .collect::<serde_json::Result<_>>()?;
    Ok(ReadPageReply::Ok {
        target: target(),
        page: AssembledPage {
            pin_id: "pin".into(),
            as_of: SessionPosition::SavedHistory {
                history_id: "book".into(),
                event: DecimalPosition(5000),
            },
            messages,
            older: if start == 1 {
                PageEdge::Exhausted
            } else {
                PageEdge::More {
                    from: DecimalPosition(start),
                }
            },
            newer: if end == 5000 {
                PageEdge::Exhausted
            } else {
                PageEdge::More {
                    from: DecimalPosition(end),
                }
            },
            hit: depth.map(|_| HitMatch::Unchanged),
            hit_depth: depth,
        },
    })
}
fn live(order: u64) -> serde_json::Result<SessionObservation> {
    Ok(SessionObservation::Live {
        cursor: Cursor {
            epoch: 1,
            sequence: order,
        },
        record: OrderedRecord {
            sequence: order,
            event: TranscriptEvent::SessionItem {
                item: message(order, "live")?,
            },
        },
    })
}

#[test]
fn fifty_pages_then_search_and_live_walk_keep_only_contiguous_messages() {
    let limits =
        ProjectionLimits::new(400, 4 * 1024 * 1024, 100, 400 * 1024, 600, 256 * 1024).unwrap();
    let (mut p, first, args) = SessionProjection::open(target(), 1, limits).unwrap();
    assert_eq!(args.selector, PageSelector::Newest);
    assert_eq!(args.message_limit, 100);
    assert_eq!(first.sequence, 1);
    assert_eq!(p.in_flight(), Some(&first));
    assert!(p.request_older().is_none());
    let mut request = (first, args);
    for step in 0..50 {
        let end = 5000 - step * 100;
        let start = end - 99;
        if step != 0 {
            assert_eq!(
                request.1.selector,
                PageSelector::OlderThan {
                    pin_id: "pin".into(),
                    before: DecimalPosition(end + 1)
                }
            );
        }
        let delta = p
            .publish(request.0.clone(), page(start, end, "text", None).unwrap())
            .unwrap();
        if step > 0 {
            assert!(matches!(
                delta,
                WindowDelta::PrependedOlder {
                    added_count: 100,
                    ..
                }
            ));
        }
        assert!(p.in_flight().is_none());
        assert_eq!(
            p.messages().len(),
            usize::try_from(((step + 1) * 100).min(400)).unwrap()
        );
        assert!(p.retained_bytes() <= limits.max_retained_bytes());
        assert_eq!(p.newer_trimmed(), step >= 4);
        for (row, n) in p.messages().iter().zip(start..) {
            assert_eq!(row.stable_id, format!("saved:book:item:m{n}"));
            assert!(matches!(
                row.items.as_slice(),
                [ProjectedItem::UserMessage { .. }]
            ));
        }
        if start > 1 {
            request = p.request_older().unwrap();
        }
    }
    assert!(p.request_older().is_none());
    let hit = SearchHitRef {
        history_id: "book".into(),
        item_id: "m4401".into(),
        place: DecimalPosition(4401),
        revision: DecimalPosition(4401),
    };
    let (ticket, args) = p.request_newest_through_hit(hit);
    assert_eq!(args.message_limit, 600);
    assert!(matches!(
        p.publish(ticket, page(4401, 5000, "match", Some(600)).unwrap()),
        Ok(WindowDelta::Replaced {
            evicted_newest_count: 200,
            hit_depth: Some(600),
            ..
        })
    ));
    assert_eq!(p.messages()[0].position, DecimalPosition(4401));
    assert_eq!(p.messages()[399].position, DecimalPosition(4800));
    assert!(p.newer_trimmed());
    assert_eq!(
        p.apply_observation(1, live(5001).unwrap()),
        Ok(ObservationDelta::UnseenNewerActivity)
    );
    let (ticket, _) = p.refresh_newest();
    p.publish(ticket, page(4901, 5000, "latest", None).unwrap())
        .unwrap();
    let (older, _) = p.request_older().unwrap();
    for order in 5001..=5500 {
        let delta = p.apply_observation(1, live(order).unwrap()).unwrap();
        let evictions = usize::from(order > 5300);
        assert!(
            matches!(delta,ObservationDelta::ItemApplied{evicted_oldest_count,..} if evicted_oldest_count==evictions)
        );
        assert_eq!(
            p.messages().len(),
            usize::try_from((order - 4900).min(400)).unwrap()
        );
        assert_eq!(
            p.messages()[0].position,
            DecimalPosition((order - 399).max(4901))
        );
        assert_eq!(p.in_flight().is_some(), order <= 5300);
    }
    assert_eq!(
        p.older(),
        &OlderEdge::LiveEvicted {
            oldest_retained: DecimalPosition(5101)
        }
    );
    assert!(p.request_older().is_none());
    assert_eq!(
        p.publish(older, page(4801, 4900, "stale", None).unwrap()),
        Ok(WindowDelta::IgnoredStale)
    );
    assert_eq!(p.detach(), target());
}
#[test]
fn byte_limit_trims_whole_messages_independently_of_count() {
    let text = "大".repeat(1200);
    let charge = message(4999, &text).unwrap().byte_len();
    let budget = u32::try_from(charge * 2).unwrap();
    let limits = ProjectionLimits::new(400, charge * 2, 60, budget, 600, 1024).unwrap();
    let (mut p, first, _) = SessionProjection::open(target(), 1, limits).unwrap();
    p.publish(first, page(4999, 5000, &text, None).unwrap())
        .unwrap();
    assert_eq!(p.retained_bytes(), charge * 2);
    let (older, _) = p.request_older().unwrap();
    assert!(matches!(
        p.publish(older, page(4998, 4998, &text, None).unwrap()),
        Ok(WindowDelta::PrependedOlder {
            added_count: 1,
            evicted_newest_count: 1,
            ..
        })
    ));
    assert_eq!(p.retained_bytes(), charge * 2);
    assert_eq!(p.messages().len(), 2);
    assert_eq!(p.messages()[1].position, DecimalPosition(4999));
    assert!(p.newer_trimmed());
}
