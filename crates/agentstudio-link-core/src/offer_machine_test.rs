use agentstudio_link_wire::SwitchNumber;

use super::*;

const CONTROL: u64 = 0;
const SCREEN_LIVE: u64 = 4;
const SCREEN_PAGE: u64 = 8;
const OTHER_PAGE: u64 = 12;

fn session(id: &str) -> SessionRef {
    SessionRef {
        session_id: id.to_owned(),
        history: 1,
    }
}

fn focus(number: u64, id: &str) -> ScreenFocus {
    ScreenFocus {
        switch_number: SwitchNumber(number),
        session: session(id),
    }
}

fn machine_with_lanes() -> OfferMachine {
    let mut machine = OfferMachine::new();
    machine.apply_focus(&focus(1, "screen"));
    machine
        .open_lane(CONTROL, StreamKind::Control, None)
        .unwrap();
    machine
        .open_lane(SCREEN_LIVE, StreamKind::LiveFollow, Some(session("screen")))
        .unwrap();
    machine
        .open_lane(SCREEN_PAGE, StreamKind::Page, Some(session("screen")))
        .unwrap();
    machine
        .open_lane(OTHER_PAGE, StreamKind::Page, Some(session("other")))
        .unwrap();
    machine
}

#[test]
fn a_ready_page_gets_a_turn_after_at_most_four_live_offers() {
    let mut machine = machine_with_lanes();
    machine.enqueue(SCREEN_PAGE, vec![7; 64 * 1024]);
    let mut turns_until_page = None;
    for turn in 1..=10 {
        machine.enqueue(SCREEN_LIVE, vec![1; 5]);
        let plan = machine.turn(|_| true);
        if plan.writes.iter().any(|write| write.history) {
            turns_until_page = Some(turn);
            break;
        }
    }
    assert_eq!(turns_until_page, Some(5));
}

#[test]
fn control_goes_first_and_history_is_one_piece_of_at_most_16_kib() {
    let mut machine = machine_with_lanes();
    machine.enqueue(SCREEN_PAGE, vec![7; 64 * 1024]);
    machine.enqueue(CONTROL, vec![9; 3]);
    let plan = machine.turn(|_| true);
    assert_eq!(plan.writes[0].stream_id, CONTROL);
    let history: Vec<_> = plan.writes.iter().filter(|write| write.history).collect();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].bytes.len(), OFFER_PIECE_BYTES);
}

#[test]
fn after_a_switch_the_new_sessions_bytes_go_ahead_of_the_old_page() {
    let mut machine = machine_with_lanes();
    machine.enqueue(OTHER_PAGE, vec![1; 64 * 1024]);
    machine.enqueue(SCREEN_PAGE, vec![2; 64 * 1024]);
    machine.apply_focus(&focus(2, "other"));
    // A late, lower switch is ignored.
    assert!(!machine.apply_focus(&focus(1, "screen")));
    let plan = machine.turn(|_| true);
    assert_eq!(plan.writes[0].stream_id, OTHER_PAGE);
}

#[test]
fn a_stopped_stream_is_handled_first_and_offers_nothing_more() {
    let mut machine = machine_with_lanes();
    machine.enqueue(SCREEN_PAGE, vec![2; 64 * 1024]);
    machine.stop(SCREEN_PAGE);
    let plan = machine.turn(|_| true);
    assert_eq!(plan.cancelled_reads, vec![SCREEN_PAGE]);
    assert!(plan.writes.is_empty());
    assert!(!machine.enqueue(SCREEN_PAGE, vec![1]));
}

#[test]
fn cutting_a_lane_keeps_the_rest_of_a_frame_already_partly_written() {
    let mut machine = machine_with_lanes();
    machine.enqueue(SCREEN_LIVE, vec![1; 100]);
    machine.enqueue(SCREEN_LIVE, vec![2; 100]);
    let plan = machine.turn(|_| true);
    let written = &plan.writes[0];
    // The transport took 40 of the first frame's 100 bytes.
    machine.requeue_front(SCREEN_LIVE, written.bytes[40..].to_vec());
    assert_eq!(
        machine.discard_pending(SCREEN_LIVE),
        100,
        "only the whole frame after it"
    );
    assert_eq!(machine.pending_bytes(SCREEN_LIVE), Some(60));
    machine.enqueue(SCREEN_LIVE, vec![9; 5]);
    let rest = machine.turn(|_| true);
    assert_eq!(
        rest.writes[0].bytes,
        vec![1; 60],
        "the frame is finished first"
    );
}

#[test]
fn a_lane_is_off_a_frame_boundary_only_while_part_of_a_frame_waits() {
    let mut machine = machine_with_lanes();
    machine.enqueue(SCREEN_LIVE, vec![1; 100]);
    let before = machine.has_partial_frame(SCREEN_LIVE);
    let plan = machine.turn(|_| true);
    machine.requeue_front(SCREEN_LIVE, plan.writes[0].bytes[40..].to_vec());
    let mid_frame = machine.has_partial_frame(SCREEN_LIVE);
    let rest = machine.turn(|_| true);

    assert!(!before, "a whole frame waiting is on a boundary");
    assert!(mid_frame);
    assert_eq!(rest.writes[0].bytes, vec![1; 60]);
    assert!(!machine.has_partial_frame(SCREEN_LIVE));
}

#[test]
fn a_command_reply_goes_at_rank_one_ahead_of_the_screen() {
    let mut machine = machine_with_lanes();
    machine.enqueue(SCREEN_LIVE, vec![1; 10]);
    machine.enqueue(SCREEN_PAGE, vec![2; 10]);
    machine
        .open_lane(40, StreamKind::Command, Some(session("other")))
        .unwrap();
    machine.enqueue(40, vec![3; 10]);

    let plan = machine.turn(|_| true);

    assert_eq!(plan.writes[0].stream_id, 40);
    assert_eq!(plan.writes[0].class, OfferClass::Control);
    assert!(!plan.writes[0].history);
    assert_eq!(plan.writes[1].stream_id, SCREEN_LIVE);
}

#[test]
fn a_command_stream_past_the_upward_slots_is_refused_and_changes_nothing() {
    let mut machine = machine_with_lanes();
    for slot in 0..UPWARD_STREAM_SLOTS as u64 {
        machine
            .open_lane(40 + 4 * slot, StreamKind::Command, None)
            .unwrap();
    }
    let before = format!("{machine:?}");
    assert_eq!(
        machine.open_lane(100, StreamKind::Command, None),
        Err(StreamRefusal::CommandStreamsFull)
    );
    assert_eq!(machine.refused_commands(), 1);
    let after = format!("{machine:?}").replace("refused_commands: 1", "refused_commands: 0");
    assert_eq!(before, after);
    // A slot that frees takes the next command stream.
    machine.close_lane(40);
    assert_eq!(machine.open_lane(100, StreamKind::Command, None), Ok(()));
}

/// Opens a page lane for the screen's session and one for another, each with
/// four pieces waiting, switches to the other, and writes every piece:
/// returns the order the two pages' writes were offered in.
fn pages_written_after_a_switch(mut machine: OfferMachine) -> Vec<u64> {
    machine.apply_focus(&focus(1, "screen"));
    machine
        .open_lane(SCREEN_PAGE, StreamKind::Page, Some(session("screen")))
        .unwrap();
    machine
        .open_lane(OTHER_PAGE, StreamKind::Page, Some(session("other")))
        .unwrap();
    machine.enqueue(SCREEN_PAGE, vec![1; 4 * OFFER_PIECE_BYTES]);
    machine.enqueue(OTHER_PAGE, vec![2; 4 * OFFER_PIECE_BYTES]);
    machine.apply_focus(&focus(2, "other"));
    let mut order = Vec::new();
    for _ in 0..8 {
        order.extend(
            machine
                .turn(|_| true)
                .writes
                .iter()
                .map(|write| write.stream_id),
        );
    }
    order
}

#[test]
fn a_switch_reranks_open_lanes_unless_the_build_ranks_each_lane_once_at_open() {
    // Arrange
    let product = OfferMachine::new();
    let ranked_once = OfferMachine::ranking_once_at_open();

    // Act
    let product_order = pages_written_after_a_switch(product);
    let ranked_once_order = pages_written_after_a_switch(ranked_once);

    // Assert: the product offers every piece of the new session's page
    // first; the wrong build keeps the old page on the screen's rank and
    // finishes it first.
    assert_eq!(
        product_order,
        [OTHER_PAGE; 4]
            .into_iter()
            .chain([SCREEN_PAGE; 4])
            .collect::<Vec<_>>()
    );
    assert_eq!(
        ranked_once_order,
        [SCREEN_PAGE; 4]
            .into_iter()
            .chain([OTHER_PAGE; 4])
            .collect::<Vec<_>>()
    );
}
