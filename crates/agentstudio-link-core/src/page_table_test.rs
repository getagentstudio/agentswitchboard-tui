use agentstudio_link_wire::RouterFrame;

use super::*;

fn at(millis: u64) -> LinkInstant {
    LinkInstant::from_millis(millis)
}

fn stream(connection: u64, stream_id: u64) -> StreamRef {
    StreamRef {
        connection: ConnectionNumber(connection),
        stream_id,
    }
}

fn whole_page() -> CheckedPage {
    CheckedPage {
        items: vec![RouterFrame::new(vec![1, 2, 3]).unwrap()],
        end: PageEnd::Whole {
            as_of: 9,
            item_count: 1,
        },
    }
}

#[test]
fn three_cancels_then_a_fourth_request_starts_at_once() {
    let mut table = PageTable::new();
    for id in 1..=3 {
        table.ask(RequestId(id), PageKind::History, at(0));
        table
            .start_reading(RequestId(id), stream(1, id * 4), 10, at(0))
            .unwrap();
        table.cancel(RequestId(id), at(1));
    }
    assert_eq!(table.abandoning_count(), 3);
    assert_eq!(table.room_held_bytes(), 0, "cancel frees room at once");
    table.ask(RequestId(4), PageKind::History, at(2));
    assert_eq!(table.next_startable(10), Some(RequestId(4)));
    table
        .start_reading(RequestId(4), stream(1, 16), 10, at(2))
        .unwrap();
}

#[test]
fn abandoned_streams_never_pass_six_when_open_reads_are_cancelled_or_expire() {
    // V5's shrunk counterexample: five abandoned, then reads started behind
    // them, then the deadline ends every open read.
    let mut table = PageTable::new();
    for id in 1..=5 {
        table.ask(RequestId(id), PageKind::History, at(0));
        table
            .start_reading(RequestId(id), stream(1, id * 4), 10, at(0))
            .unwrap();
        table.cancel(RequestId(id), at(0));
    }
    for id in 6..=7 {
        table.ask(RequestId(id), PageKind::History, at(0));
    }
    table
        .start_reading(RequestId(6), stream(1, 24), 10, at(0))
        .unwrap();
    assert_eq!(
        table.start_reading(RequestId(7), stream(1, 28), 10, at(0)),
        Err(StartRefusal::NoAbandoningPlace),
        "the sixth place is claimed by the read already running"
    );
    table.on_tick(at(30_000));
    assert_eq!(table.abandoning_count(), 6);
}

#[test]
fn a_cancel_and_a_hand_over_in_either_order_show_the_page_whole_or_not_at_all() {
    let mut table = PageTable::new();
    table.ask(RequestId(1), PageKind::History, at(0));
    table
        .start_reading(RequestId(1), stream(1, 0), 10, at(0))
        .unwrap();
    table.stream_finished(stream(1, 0), Ok(whole_page()), at(1));
    table.cancel(RequestId(1), at(1));
    assert_eq!(
        table.hand_over(RequestId(1), at(1)),
        vec![PageEffect::Refused]
    );
    assert_eq!(table.publications(RequestId(1)), 0);

    table.ask(RequestId(2), PageKind::History, at(0));
    table
        .start_reading(RequestId(2), stream(1, 4), 10, at(0))
        .unwrap();
    table.stream_finished(stream(1, 4), Ok(whole_page()), at(1));
    assert_eq!(
        table.hand_over(RequestId(2), at(1)),
        vec![PageEffect::Publish {
            request: RequestId(2),
            page: whole_page()
        }]
    );
    assert_eq!(
        table.cancel(RequestId(2), at(1)),
        vec![PageEffect::Accepted]
    );
    assert_eq!(table.publications(RequestId(2)), 1);
}

#[test]
fn a_lost_link_ends_the_attempt_not_the_request() {
    let mut table = PageTable::new();
    table.ask(RequestId(1), PageKind::History, at(0));
    table
        .start_reading(RequestId(1), stream(1, 0), 10, at(0))
        .unwrap();
    table.part_arrived(stream(1, 0), 4096, at(1));
    table.link_lost(ConnectionNumber(1));
    assert_eq!(table.state(RequestId(1)), Some(&PageState::Asked));
    // Late data from the old connection's stream is refused.
    assert_eq!(
        table.part_arrived(stream(1, 0), 10, at(2)),
        vec![PageEffect::Refused]
    );
    table
        .start_reading(RequestId(1), stream(2, 0), 10, at(3))
        .unwrap();
    assert_eq!(
        table.on_tick(at(30_000)),
        vec![
            PageEffect::ShutdownRead(stream(2, 0)),
            PageEffect::Ended {
                request: RequestId(1),
                end: PageEnd::Failed {
                    reason: PageFailureReason::DeadlinePassed
                }
            }
        ],
        "the deadline counts from when the screen asked, across attempts"
    );
}

#[test]
fn a_refused_or_expired_page_ends_named_with_zero_publication() {
    let mut table = PageTable::new();
    table.ask(RequestId(1), PageKind::History, at(0));
    table
        .start_reading(RequestId(1), stream(1, 0), 10, at(0))
        .unwrap();
    let expired = CheckedPage {
        items: Vec::new(),
        end: PageEnd::Expired,
    };
    assert_eq!(
        table.stream_finished(stream(1, 0), Ok(expired), at(1)),
        vec![PageEffect::Ended {
            request: RequestId(1),
            end: PageEnd::Expired
        }]
    );
    assert_eq!(
        table.hand_over(RequestId(1), at(1)),
        vec![PageEffect::Refused]
    );
    assert_eq!(table.publications(RequestId(1)), 0);
}

#[test]
fn a_whole_page_finishing_at_its_deadline_before_the_tick_is_never_shown() {
    let mut table = PageTable::new();
    table.ask(RequestId(1), PageKind::History, at(0));
    table
        .start_reading(RequestId(1), stream(1, 0), 10, at(0))
        .unwrap();
    // The page's last bytes and clean finish are read at the deadline, in a
    // turn that reads before it ticks.
    let deadline = u64::try_from(PAGE_DEADLINE.as_millis()).unwrap();
    assert_eq!(
        table.stream_finished(stream(1, 0), Ok(whole_page()), at(deadline)),
        vec![PageEffect::Ended {
            request: RequestId(1),
            end: PageEnd::Failed {
                reason: PageFailureReason::DeadlinePassed
            }
        }]
    );
    assert_eq!(
        table.hand_over(RequestId(1), at(deadline)),
        vec![PageEffect::Refused]
    );
    assert!(
        table.on_tick(at(deadline)).is_empty(),
        "the tick finds it already ended, once"
    );
    assert_eq!(table.publications(RequestId(1)), 0);

    // One millisecond earlier, the same page is shown.
    table.ask(RequestId(2), PageKind::History, at(0));
    table
        .start_reading(RequestId(2), stream(1, 4), 10, at(0))
        .unwrap();
    table.stream_finished(stream(1, 4), Ok(whole_page()), at(deadline - 1));
    assert_eq!(table.publications(RequestId(2)), 0);
    assert!(matches!(
        table.hand_over(RequestId(2), at(deadline - 1)).as_slice(),
        [PageEffect::Publish { .. }]
    ));
}

#[test]
fn a_checked_page_whose_turn_comes_at_its_deadline_ends_unshown() {
    let mut table = PageTable::new();
    table.ask(RequestId(1), PageKind::History, at(0));
    table
        .start_reading(RequestId(1), stream(1, 0), 10, at(0))
        .unwrap();
    let deadline = u64::try_from(PAGE_DEADLINE.as_millis()).unwrap();
    // Checked a millisecond before the deadline; the screen has no room yet.
    table.stream_finished(stream(1, 0), Ok(whole_page()), at(deadline - 1));
    assert_eq!(
        table.checked_page_bytes(RequestId(1)),
        Some(whole_page().storage_bytes()),
        "the item's bytes and its slot"
    );
    assert_eq!(
        table.hand_over(RequestId(1), at(deadline)),
        vec![PageEffect::Ended {
            request: RequestId(1),
            end: PageEnd::Failed {
                reason: PageFailureReason::DeadlinePassed
            }
        }]
    );
    assert_eq!(table.publications(RequestId(1)), 0);
    assert_eq!(table.room_held_bytes(), 0, "its room is let go");
    assert!(
        table.on_tick(at(deadline)).is_empty(),
        "the tick finds it already ended, once"
    );
}

#[test]
fn a_checked_page_waiting_when_its_connection_is_lost_is_let_go_and_asked_again() {
    let mut table = PageTable::new();
    table.ask(RequestId(1), PageKind::History, at(0));
    table
        .start_reading(RequestId(1), stream(1, 4), 10, at(0))
        .unwrap();
    table.stream_finished(stream(1, 4), Ok(whole_page()), at(1));
    assert_eq!(
        table.checked_page_bytes(RequestId(1)),
        Some(whole_page().storage_bytes()),
        "the item's bytes and its slot"
    );

    // Losing another connection leaves it waiting.
    table.link_lost(ConnectionNumber(2));
    assert_eq!(
        table.checked_page_bytes(RequestId(1)),
        Some(whole_page().storage_bytes()),
        "the item's bytes and its slot"
    );

    table.link_lost(ConnectionNumber(1));
    assert_eq!(table.state(RequestId(1)), Some(&PageState::Asked));
    assert_eq!(table.checked_page_bytes(RequestId(1)), None);
    assert_eq!(table.room_held_bytes(), 0, "its room is let go");
    assert_eq!(
        table.hand_over(RequestId(1), at(2)),
        vec![PageEffect::Refused],
        "the first connection's page is never handed on"
    );

    // Read again on the next connection, and shown once with that answer.
    table
        .start_reading(RequestId(1), stream(2, 4), 10, at(3))
        .unwrap();
    let again = CheckedPage {
        items: vec![RouterFrame::new(vec![7; 5]).unwrap()],
        end: PageEnd::Whole {
            as_of: 10,
            item_count: 1,
        },
    };
    table.stream_finished(stream(2, 4), Ok(again.clone()), at(4));
    assert_eq!(
        table.hand_over(RequestId(1), at(5)),
        vec![PageEffect::Publish {
            request: RequestId(1),
            page: again
        }]
    );
    assert_eq!(table.publications(RequestId(1)), 1);
}

/// 2,100 requests asked, read, checked and shown one after another: the
/// table remembers at most `REMEMBERED_ENDED_REQUESTS` endings and its
/// tracked memory stops growing; a recent request number asked again is
/// still refused, and every request was shown once.
#[test]
fn ended_requests_are_remembered_up_to_a_fixed_number_and_memory_stays_bounded() {
    let mut table = PageTable::new();
    let mut tracked_after_the_limit = None;
    for id in 1..=2_100u64 {
        let request = RequestId(id);
        table.ask(request, PageKind::History, at(id));
        table
            .start_reading(request, stream(1, id * 4), 10, at(id))
            .unwrap();
        table.stream_finished(stream(1, id * 4), Ok(whole_page()), at(id));
        assert!(matches!(
            table.hand_over(request, at(id)).as_slice(),
            [PageEffect::Publish { .. }]
        ));
        assert_eq!(table.publications(request), 1, "request {id} shown once");
        assert!(table.remembered_requests() <= REMEMBERED_ENDED_REQUESTS);
        // Past the limit, endings are forgotten in sequence: one range.
        if id == 1_100 {
            tracked_after_the_limit = Some(table.tracked_bytes());
        }
    }
    assert_eq!(table.remembered_requests(), REMEMBERED_ENDED_REQUESTS);
    assert_eq!(table.forgotten_requests().ranges(), 1);
    assert_eq!(
        Some(table.tracked_bytes()),
        tracked_after_the_limit,
        "memory stopped growing past the limit"
    );
    assert!(
        table.tracked_bytes()
            <= REMEMBERED_ENDED_REQUESTS * ENDED_REQUEST_RECORD_BYTES
                + crate::ended_ids::FORGOTTEN_ID_RANGE_RECORD_BYTES
                + std::mem::size_of::<Option<RequestId>>(),
        "{} B",
        table.tracked_bytes()
    );
    // A recent number asked again is refused and changes nothing.
    assert_eq!(
        table.ask(RequestId(2_100), PageKind::History, at(3_000)),
        vec![PageEffect::Refused]
    );
    assert_eq!(table.publications(RequestId(2_100)), 1);
    assert_eq!(
        table.cancel(RequestId(2_100), at(3_000)),
        vec![PageEffect::Accepted],
        "a cancel after a remembered ending has no effect"
    );
    // The oldest endings are forgotten in full, yet a replay of one is
    // still refused: its number is among the forgotten numbers (V5, at
    // most once per request).
    assert_eq!(table.state(RequestId(1)), None);
    let refused_before = table.refused_events();
    assert_eq!(
        table.ask(RequestId(1), PageKind::History, at(3_000)),
        vec![PageEffect::Refused],
        "a forgotten request number asked again is refused"
    );
    assert_eq!(table.refused_events(), refused_before + 1);
    assert_eq!(table.state(RequestId(1)), None, "nothing was opened");
    assert_eq!(table.next_startable(10), None, "nothing to read");
    assert_eq!(
        table.cancel(RequestId(1), at(3_000)),
        vec![PageEffect::Accepted],
        "a cancel after a forgotten ending has no effect"
    );
}

/// Read, check and show one request through the table.
fn shown(table: &mut PageTable, id: u64, at_ms: u64) {
    let request = RequestId(id);
    assert_eq!(
        table.ask(request, PageKind::History, at(at_ms)),
        vec![PageEffect::Accepted]
    );
    table
        .start_reading(request, stream(1, id * 4), 10, at(at_ms))
        .unwrap();
    table.stream_finished(stream(1, id * 4), Ok(whole_page()), at(at_ms));
    assert!(matches!(
        table.hand_over(request, at(at_ms)).as_slice(),
        [PageEffect::Publish { .. }]
    ));
}

/// F12: requests 2 to 1,026 end in order, so request 2 is forgotten in
/// full. Request 1, never asked before, is still taken and shown once; a
/// replay of request 2 is refused.
#[test]
fn a_lower_number_never_asked_is_taken_while_a_forgotten_one_is_refused() {
    let mut table = PageTable::new();
    for id in 2..=1_026u64 {
        shown(&mut table, id, id);
    }
    assert_eq!(table.state(RequestId(2)), None, "request 2 is forgotten");
    assert_eq!(table.forgotten_requests().ranges(), 1);
    assert_eq!(table.forgotten_requests().floor(), None);

    shown(&mut table, 1, 2_000);
    assert_eq!(table.publications(RequestId(1)), 1, "request 1 shown once");

    assert_eq!(
        table.ask(RequestId(2), PageKind::History, at(2_001)),
        vec![PageEffect::Refused],
        "a replay of a forgotten request is refused"
    );
    assert_eq!(table.state(RequestId(2)), None, "nothing was opened");
    assert_eq!(table.next_startable(10), None);
}

/// F12 at the cap: 1,282 requests with scattered even numbers 10 to 2,572
/// end in order. 1,024 stay remembered; the 258 forgotten exceed the 256
/// kept ranges, so 10 and 12 fold into the floor 12. A never-asked 11, at
/// or below that floor, is refused with a reason the screen is told (R17);
/// an exact replay (14, kept in a range, or 600, remembered) is refused
/// silently; a never-asked 13 above the floor is taken.
#[test]
fn at_the_folded_floor_a_lower_number_is_refused_with_a_reason_and_a_replay_silently() {
    let mut table = PageTable::new();
    for index in 0..1_282u64 {
        let id = 10 + 2 * index;
        shown(&mut table, id, id);
    }
    let forgotten = table.forgotten_requests();
    assert_eq!(
        forgotten.ranges(),
        crate::ended_ids::MAX_FORGOTTEN_ID_RANGES
    );
    assert_eq!(forgotten.floor(), Some(RequestId(12)));

    // The gateway classifies before it counts asks in flight: the same
    // answers, with nothing asked.
    assert_eq!(table.classify_ask(RequestId(11)), AskClass::AtOrBelowFloor);
    for replay in [14, 524, 600, 2_572] {
        assert_eq!(table.classify_ask(RequestId(replay)), AskClass::Replay);
    }
    assert_eq!(table.classify_ask(RequestId(13)), AskClass::Fresh);

    let refused_before = table.refused_events();
    assert_eq!(
        table.ask(RequestId(11), PageKind::History, at(5_000)),
        vec![PageEffect::AskRefused {
            request: RequestId(11),
            reason: PageAskRefusal::BelowReplayFloor,
        }],
        "a number at or below the floor is refused with its reason"
    );
    assert_eq!(table.refused_events(), refused_before + 1);
    assert_eq!(table.state(RequestId(11)), None, "nothing was opened");
    assert_eq!(table.next_startable(10), None, "nothing to read");

    for replay in [14, 524, 600, 2_572] {
        assert_eq!(
            table.ask(RequestId(replay), PageKind::History, at(5_000)),
            vec![PageEffect::Refused],
            "an exact replay of {replay} is refused silently"
        );
    }
    assert_eq!(table.next_startable(10), None);

    shown(&mut table, 13, 5_000);
    assert_eq!(
        table.publications(RequestId(13)),
        1,
        "a new number above the floor is taken and shown once"
    );

    table.ask(RequestId(15), PageKind::History, at(5_001));
    assert_eq!(
        table.classify_ask(RequestId(15)),
        AskClass::Replay,
        "an open number is a replay"
    );
}

#[test]
fn a_newer_search_cancels_the_older_one() {
    let mut table = PageTable::new();
    table.ask(RequestId(1), PageKind::Search, at(0));
    let effects = table.ask(RequestId(2), PageKind::Search, at(1));
    assert!(effects.contains(&PageEffect::Ended {
        request: RequestId(1),
        end: PageEnd::Cancelled
    }));
    assert_eq!(table.state(RequestId(2)), Some(&PageState::Asked));
}
