//! V5 pinned cases: one directed sequence per wrong build the plan names
//! (Step 2 "Proof to produce"), so each wrong build fails here whatever the
//! generated sequences happen to reach.

use agentstudio_link_core::{
    Coverage, FollowEffect, FollowMachine, LinkInstant, OfferMachine, PageEffect, PageKind,
    PageTable, StreamRef, WitnessAnswer, WitnessVerdict,
};
use agentstudio_link_wire::wire_limits::{
    LIVE_OFFERS_BEFORE_PAGE_TURN, PAGE_DEADLINE, UPWARD_STREAM_SLOTS,
};
use agentstudio_link_wire::{
    CheckedPage, ConnectionNumber, EventNumber, FollowEnd, LinkMessage, PageEnd, RequestId,
    RouterFrame, ScreenFocus, SessionRef, StreamKind, StreamRefusal, SwitchNumber,
};

fn at(millis: u64) -> LinkInstant {
    LinkInstant::from_millis(millis)
}

fn stream(connection: u64, stream_id: u64) -> StreamRef {
    StreamRef {
        connection: ConnectionNumber(connection),
        stream_id,
    }
}

fn whole() -> CheckedPage {
    CheckedPage {
        items: vec![RouterFrame::new(vec![5; 32]).unwrap()],
        end: PageEnd::Whole {
            as_of: 1,
            item_count: 1,
        },
    }
}

fn session(name: &str) -> SessionRef {
    SessionRef {
        session_id: name.to_owned(),
        history: 1,
    }
}

#[test]
fn wrong_build_reject_all_fails_a_valid_page_is_handed_on() {
    let mut pages = PageTable::new();
    pages.ask(RequestId(1), PageKind::History, at(0));
    pages
        .start_reading(RequestId(1), stream(1, 0), 4, at(0))
        .unwrap();
    pages.part_arrived(stream(1, 0), 32, at(10));
    pages.stream_finished(stream(1, 0), Ok(whole()), at(10));
    assert_eq!(
        pages.hand_over(RequestId(1), at(10)),
        vec![PageEffect::Publish {
            request: RequestId(1),
            page: whole()
        }]
    );
}

#[test]
fn wrong_build_half_page_publisher_fails_a_cut_page_shows_nothing_then_once() {
    let mut pages = PageTable::new();
    pages.ask(RequestId(1), PageKind::History, at(0));
    pages
        .start_reading(RequestId(1), stream(1, 0), 4, at(0))
        .unwrap();
    // Half a page arrives: it is taken in, nothing of it is handed on.
    assert_eq!(
        pages.part_arrived(stream(1, 0), 16_384, at(1)),
        vec![PageEffect::Accepted]
    );
    assert_eq!(
        pages.link_lost(ConnectionNumber(1)),
        vec![PageEffect::Accepted]
    );
    assert_eq!(pages.publications(RequestId(1)), 0);
    pages
        .start_reading(RequestId(1), stream(2, 0), 4, at(2))
        .unwrap();
    assert_eq!(
        pages.part_arrived(stream(2, 0), 32, at(3)),
        vec![PageEffect::Accepted]
    );
    assert_eq!(
        pages.stream_finished(stream(2, 0), Ok(whole()), at(3)),
        vec![PageEffect::Accepted]
    );
    assert_eq!(
        pages.hand_over(RequestId(1), at(3)),
        vec![PageEffect::Publish {
            request: RequestId(1),
            page: whole()
        }],
        "the page read again is handed on whole"
    );
    assert_eq!(
        pages.hand_over(RequestId(1), at(3)),
        vec![PageEffect::Refused]
    );
    assert_eq!(pages.publications(RequestId(1)), 1);
}

#[test]
fn wrong_build_held_retirement_room_fails_three_cancels_then_a_fourth() {
    let mut pages = PageTable::new();
    for id in 1..=3 {
        pages.ask(RequestId(id), PageKind::History, at(0));
        pages
            .start_reading(RequestId(id), stream(1, id * 4), 8, at(0))
            .unwrap();
        pages.cancel(RequestId(id), at(1));
    }
    pages.ask(RequestId(4), PageKind::History, at(2));
    assert_eq!(
        pages.start_reading(RequestId(4), stream(1, 32), 8, at(2)),
        Ok(()),
        "three cancelled reads hold no room: a fourth read starts"
    );
    assert_eq!(
        pages.room_held_bytes(),
        agentstudio_link_core::PAGE_ROOM_BYTES
    );
}

#[test]
fn wrong_build_saturation_hang_fails_every_request_ends_by_its_deadline() {
    let mut pages = PageTable::new();
    for id in 1..=12 {
        pages.ask(RequestId(id), PageKind::History, at(0));
    }
    // No stream numbers are ever free: nothing starts, nothing waits forever.
    assert_eq!(pages.next_startable(0), None);
    let effects = pages.on_tick(at(u64::try_from(PAGE_DEADLINE.as_millis()).unwrap()));
    let ended = effects
        .iter()
        .filter(|effect| matches!(effect, PageEffect::Ended { .. }))
        .count();
    assert_eq!(ended, 12);
    assert_eq!(pages.open_requests().count(), 0);
}

#[test]
fn wrong_build_rapid_switch_regression_fails_the_highest_switch_wins() {
    let mut offers = OfferMachine::new();
    for (number, name) in [(5, "five"), (4, "four"), (3, "three")] {
        offers.apply_focus(&ScreenFocus {
            switch_number: SwitchNumber(number),
            session: session(name),
        });
    }
    assert_eq!(offers.applied().unwrap().session, session("five"));
}

#[test]
fn wrong_build_live_starving_page_fails_the_page_gets_the_fifth_turn() {
    let mut offers = OfferMachine::new();
    offers.apply_focus(&ScreenFocus {
        switch_number: SwitchNumber(1),
        session: session("screen"),
    });
    offers
        .open_lane(4, StreamKind::LiveFollow, Some(session("screen")))
        .unwrap();
    offers
        .open_lane(8, StreamKind::Page, Some(session("screen")))
        .unwrap();
    offers.enqueue(8, vec![1; 100_000]);
    // Live text that never pauses: the page must get a turn after at most
    // A29's live offers, every time, and keep making progress. An earlier
    // turn for the page is allowed (R13 bounds the wait, not its length).
    let pending_at_start = offers.pending_bytes(8).unwrap();
    for _page_turn in 0..3 {
        let mut live_offers_before_page = 0;
        loop {
            offers.enqueue(4, vec![2; 5]);
            let plan = offers.turn(|_| true);
            if plan
                .writes
                .iter()
                .any(|write| write.history && write.stream_id == 8 && !write.bytes.is_empty())
            {
                break;
            }
            live_offers_before_page += 1;
            assert!(
                live_offers_before_page <= LIVE_OFFERS_BEFORE_PAGE_TURN,
                "the page waited past {LIVE_OFFERS_BEFORE_PAGE_TURN} live offers"
            );
        }
    }
    let pending_after = offers.pending_bytes(8).unwrap();
    assert!(
        pending_after < pending_at_start,
        "the page made progress: {pending_at_start} -> {pending_after} bytes left"
    );
}

#[test]
fn wrong_build_old_witness_resume_fails_unknown_coverage_at_the_same_history_rebases() {
    let (mut follow, _) = FollowMachine::after_baseline(9, EventNumber(10), at(0));
    follow.on_event(EventNumber(11), 1);
    follow.on_witness(WitnessAnswer {
        through: EventNumber(11),
        history: 9,
        coverage: Coverage::Known,
        verdict: WitnessVerdict::Yes,
    });
    follow.on_witness(WitnessAnswer {
        through: EventNumber(11),
        history: 9,
        coverage: Coverage::Unknown,
        verdict: WitnessVerdict::Yes,
    });
    assert_eq!(
        follow.on_follow_end(FollowEnd::Continue, at(1)),
        FollowEffect::NeedBaseline
    );
}

#[test]
fn wrong_build_advance_past_a_missing_report_fails_markers_5_and_7_advance_to_5() {
    let (mut follow, _) = FollowMachine::after_baseline(9, EventNumber(4), at(0));
    for (frame, event) in (5..=7).enumerate() {
        follow.on_event(EventNumber(event), frame as u64 + 1);
    }
    let yes = |through| WitnessAnswer {
        through: EventNumber(through),
        history: 9,
        coverage: Coverage::Known,
        verdict: WitnessVerdict::Yes,
    };
    follow.on_witness(yes(5));
    follow.on_report_lost(); // the report for 6 never came back
    follow.on_witness(yes(7));
    assert_eq!(follow.witnessed(), EventNumber(5));
    // A "no" never advances either.
    let (mut follow, _) = FollowMachine::after_baseline(9, EventNumber(4), at(0));
    follow.on_event(EventNumber(5), 1);
    follow.on_witness(WitnessAnswer {
        verdict: WitnessVerdict::No,
        ..yes(5)
    });
    assert_eq!(follow.witnessed(), EventNumber(4));
}

#[test]
fn wrong_build_command_mutation_fails_a_command_stream_changes_nothing() {
    // A command stream past the upward slots changes nothing (M4).
    let mut offers = OfferMachine::new();
    offers.open_lane(0, StreamKind::Control, None).unwrap();
    offers.enqueue(0, vec![1, 2, 3]);
    for slot in 0..UPWARD_STREAM_SLOTS as u64 {
        offers
            .open_lane(4 + 4 * slot, StreamKind::Command, None)
            .unwrap();
    }
    let tracked = offers.tracked_bytes();
    assert_eq!(
        offers.open_lane(400, StreamKind::Command, None),
        Err(StreamRefusal::CommandStreamsFull)
    );
    assert!(!offers.has_lane(400));
    assert_eq!(offers.command_lanes(), UPWARD_STREAM_SLOTS);
    assert_eq!(offers.tracked_bytes(), tracked);
    assert_eq!(offers.refused_commands(), 1);
}

#[test]
fn wrong_build_credit_ledger_fails_the_message_list_has_no_allowance_message() {
    // Exhaustive: adding a grant, credit, debit or repayment message makes
    // this stop compiling until it is named here (R19, D4).
    fn carries_allowance(message: &LinkMessage) -> bool {
        match message {
            LinkMessage::StreamOpen(_)
            | LinkMessage::Hello
            | LinkMessage::HelloAccepted
            | LinkMessage::ControlRefused(_)
            | LinkMessage::Switch(_)
            | LinkMessage::StreamRefused(_)
            | LinkMessage::StartOptions{..}| LinkMessage::PageRequest(_)
            | LinkMessage::PageItem(_)
            | LinkMessage::PageEnd(_)
            | LinkMessage::FollowRequest(_)
            | LinkMessage::FollowEvent(_)
            // Unsaved live text carries Router bytes, never an allowance.
            | LinkMessage::FollowPiece(_)
            | LinkMessage::FollowEnd(_)
            // The ticket authorizes reads; it grants no flow allowance.
            | LinkMessage::PresentWorkspaceTicket(_)
            | LinkMessage::WorkspaceTicketAccepted { .. }
            | LinkMessage::WorkspaceTicketRefused(_)
            // A command call, piece and reply carry Router bytes and a call
            // number; none grants or repays an allowance (M4).
            | LinkMessage::CommandCall(_)
            | LinkMessage::CommandPiece(_)
            | LinkMessage::CommandReply(_) => false,
        }
    }
    assert!(!carries_allowance(&LinkMessage::Hello));
}
