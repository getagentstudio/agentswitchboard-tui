//! The queue to the screen while the shim does not read: a checked page
//! waiting for room never outlives its connection (R33) or its deadline
//! (R18), and small outputs the daemon can repeat never take the queue past
//! its ceiling (R14). Driven through `gateway_harness`.

use std::collections::BTreeSet;

use agentstudio_link_quiche::{
    GatewayCommand, GatewayHandle, GatewayLink, GatewayOutput, GatewayOutputs, LinkSide,
    NegativeControls,
};
use agentstudio_link_wire::wire_limits::{
    GATEWAY_OUTPUT_QUEUE_BYTES, GATEWAY_PAGE_ASKS_IN_FLIGHT, GATEWAY_TRACKED_MEMORY_BYTES,
    PAGE_DEADLINE,
};
use agentstudio_link_wire::{LinkMessage, PageEnd, PageFailureReason, RequestId, RouterFrame};

use crate::gateway_harness::{
    Connection, DrivenGateway, HandSetClock, connect, connect_through_the_handle, drain, encoded,
    endings_and_refusals, item, publications_of, refused_control_reads, step,
};
use crate::turmoil_harness::page;

/// Page 1 (500,000 B) is handed on and fills the queue the shim is not
/// reading; page 2 (300,000 B) is read whole and checked, and waits for room.
fn page_two_waiting_for_room(
    gateway: &mut GatewayLink,
    connection: &mut Connection,
) -> RouterFrame {
    gateway.push_command(GatewayCommand::RequestPage(page(1, "a")));
    gateway.push_command(GatewayCommand::RequestPage(page(2, "a")));
    gateway.turn(connection.number, &mut connection.transport, false);
    connection.answer(RequestId(1), &[item(1, 250_000), item(1, 250_000)]);
    let old_answer = item(2, 300_000);
    connection.answer(RequestId(2), std::slice::from_ref(&old_answer));
    step(gateway, connection);
    assert_eq!(gateway.stats().publications.get(&RequestId(1)), Some(&1));
    assert_eq!(
        gateway.stats().publications.get(&RequestId(2)),
        None,
        "page 2 is checked and waits for room in the queue"
    );
    old_answer
}

/// The first connection is lost while its checked page 2 waits for room.
/// On the second connection the shim reads again: page 2 is never handed on
/// from the first connection's answer under the second's number; it is
/// asked again and shown once, with the second connection's answer.
#[test]
fn gateway_queue_a_page_waiting_for_room_when_its_connection_is_lost_is_asked_again_never_shown_under_the_next()
 {
    let clock = HandSetClock::starting_at_zero();
    let (mut gateway, mut outputs) = GatewayLink::new(clock, NegativeControls::none());
    let mut first = connect(&mut gateway);
    let old_answer = page_two_waiting_for_room(&mut gateway, &mut first);

    gateway.push_command(GatewayCommand::AbandonConnection);
    gateway.turn(first.number, &mut first.transport, false);
    let mut second = connect(&mut gateway);
    assert_ne!(first.number, second.number);

    // The shim reads again: the queue has room.
    let mut shown = drain(&mut outputs);
    gateway.turn(second.number, &mut second.transport, false);
    shown.extend(drain(&mut outputs));
    assert_eq!(
        publications_of(&shown, 2),
        vec![],
        "the first connection's answer is never handed on"
    );
    assert!(
        second.asked().contains_key(&RequestId(2)),
        "page 2 is asked again on the second connection"
    );

    let new_answer = item(3, 1_000);
    assert_ne!(new_answer, old_answer);
    second.answer(RequestId(2), std::slice::from_ref(&new_answer));
    step(&mut gateway, &mut second);
    shown.extend(drain(&mut outputs));
    assert_eq!(
        publications_of(&shown, 2),
        vec![(second.number, vec![new_answer])],
        "shown once, with the second connection's own answer"
    );
    assert_eq!(gateway.stats().publications.get(&RequestId(2)), Some(&1));
}

/// Page 2 is checked before its deadline and waits for room; the clock
/// reaches the deadline before the shim reads again. It ends with its
/// deadline passed and is never shown.
#[test]
fn gateway_queue_a_page_still_waiting_for_room_at_its_deadline_ends_unshown() {
    let clock = HandSetClock::starting_at_zero();
    let (mut gateway, mut outputs) = GatewayLink::new(clock.clone(), NegativeControls::none());
    let mut first = connect(&mut gateway);
    page_two_waiting_for_room(&mut gateway, &mut first);

    clock.set(u64::try_from(PAGE_DEADLINE.as_millis()).unwrap());
    let mut shown = drain(&mut outputs);
    gateway.turn(first.number, &mut first.transport, false);
    shown.extend(drain(&mut outputs));

    assert_eq!(publications_of(&shown, 2), vec![], "never shown");
    let endings: Vec<&PageEnd> = shown
        .iter()
        .filter_map(|output| match output {
            GatewayOutput::PageEnded { request, end } if *request == RequestId(2) => Some(end),
            _ => None,
        })
        .collect();
    assert_eq!(
        endings,
        vec![&PageEnd::Failed {
            reason: PageFailureReason::DeadlinePassed
        }]
    );
    assert_eq!(gateway.stats().publications.get(&RequestId(2)), None);
}

/// While the shim does not read, the daemon repeats its hello acceptance
/// 200,000 times on the control stream and then sends a control frame the
/// gateway refuses, followed by one byte at a time. The queue never passes
/// its ceiling, and a page ending the link owes the screen still gets in.
#[test]
fn gateway_queue_repeated_control_outputs_never_take_the_queue_past_its_ceiling() {
    let clock = HandSetClock::starting_at_zero();
    let (mut gateway, mut outputs) = GatewayLink::new(clock, NegativeControls::none());
    let mut first = connect(&mut gateway);
    let control = first.control_stream();
    // A page the daemon is still reading when the screen cancels it.
    gateway.push_command(GatewayCommand::RequestPage(page(9, "a")));
    gateway.turn(first.number, &mut first.transport, false);
    assert!(first.asked().contains_key(&RequestId(9)));

    let hello = encoded(first.number, LinkMessage::HelloAccepted);
    let repeated: Vec<u8> = hello
        .iter()
        .copied()
        .cycle()
        .take(hello.len() * 200_000)
        .collect();
    first.deliver(control, repeated, false);
    step(&mut gateway, &mut first);
    let mut largest = outputs.queued_bytes();
    assert!(
        largest <= GATEWAY_OUTPUT_QUEUE_BYTES,
        "200,000 repeated hello acceptances: {largest} B queued, ceiling {GATEWAY_OUTPUT_QUEUE_BYTES} B"
    );

    largest = largest.max(refused_control_reads(&mut gateway, &mut first, &outputs));
    gateway.turn(first.number, &mut first.transport, false);
    largest = largest.max(outputs.queued_bytes());
    println!(
        "largest queue {largest} B (ceiling {GATEWAY_OUTPUT_QUEUE_BYTES} B), tracked peak {} B",
        gateway.stats().peak_tracked_bytes
    );
    assert!(
        largest <= GATEWAY_OUTPUT_QUEUE_BYTES,
        "repeated refusals: {largest} B queued, ceiling {GATEWAY_OUTPUT_QUEUE_BYTES} B"
    );
    assert!(gateway.stats().peak_tracked_bytes <= GATEWAY_TRACKED_MEMORY_BYTES);

    // The screen cancels page 9: its ending still reaches the queue.
    gateway.push_command(GatewayCommand::CancelPage(RequestId(9)));
    gateway.turn(first.number, &mut first.transport, false);
    assert!(outputs.queued_bytes() <= GATEWAY_OUTPUT_QUEUE_BYTES);
    let shown = drain(&mut outputs);
    assert!(
        shown.iter().any(|output| matches!(
            output,
            GatewayOutput::PageEnded { request, end: PageEnd::Cancelled } if *request == RequestId(9)
        )),
        "the cancelled page's ending is queued"
    );
}

/// Control pressure, then asks one per turn until the gateway stops taking
/// asks and its refusals fill the queue so it cannot take one more output;
/// then the clock reaches the deadline of every ask taken, whose endings are
/// held. Returns the asks and the largest queue seen.
fn every_ask_taken_expires_into_a_full_queue(
    clock: &HandSetClock,
    gateway: &mut impl DrivenGateway,
    first: &mut Connection,
    outputs: &GatewayOutputs,
) -> (Vec<u64>, usize) {
    let each = std::mem::size_of::<GatewayOutput>();
    let mut largest = refused_control_reads(gateway, first, outputs);
    let mut asked = Vec::new();
    while GATEWAY_OUTPUT_QUEUE_BYTES - outputs.queued_bytes() >= each && asked.len() < 5_000 {
        let id = asked.len() as u64 + 1;
        gateway.command(GatewayCommand::RequestPage(page(id, "a")));
        gateway.turn_on(first);
        asked.push(id);
        largest = largest.max(outputs.queued_bytes());
    }
    assert!(
        GATEWAY_OUTPUT_QUEUE_BYTES - outputs.queued_bytes() < each,
        "the queue cannot take one more output: {} B queued",
        outputs.queued_bytes()
    );
    clock.set(u64::try_from(PAGE_DEADLINE.as_millis()).unwrap());
    gateway.turn_on(first);
    largest = largest.max(outputs.queued_bytes());
    (asked, largest)
}

/// Under control pressure, with the shim not reading, the screen asks until
/// the gateway stops taking asks, and its refusals fill the queue until it
/// cannot take one more output. Every ask taken then reaches its deadline at
/// once: their endings need far more room than is left. The queue stays
/// within its ceiling and the gateway within 3 MiB; once the shim reads
/// again, every ask taken gets exactly one `DeadlinePassed` ending and every
/// ask not taken gets its refusal and no ending.
#[test]
fn gateway_queue_every_ask_taken_gets_exactly_one_ending_when_all_expire_into_a_full_queue() {
    let clock = HandSetClock::starting_at_zero();
    let (mut gateway, mut outputs) = GatewayLink::new(clock.clone(), NegativeControls::none());
    let mut first = connect(&mut gateway);
    let (asked, largest) =
        every_ask_taken_expires_into_a_full_queue(&clock, &mut gateway, &mut first, &outputs);
    let held = gateway.stats().owed_outputs_waiting;
    println!(
        "{} asks, largest queue {largest} B (ceiling {GATEWAY_OUTPUT_QUEUE_BYTES} B), \
         {held} endings held at the deadline, tracked peak {} B",
        asked.len(),
        gateway.stats().peak_tracked_bytes
    );
    assert!(largest <= GATEWAY_OUTPUT_QUEUE_BYTES);
    assert!(gateway.stats().peak_tracked_bytes <= GATEWAY_TRACKED_MEMORY_BYTES);
    assert_eq!(
        held, GATEWAY_PAGE_ASKS_IN_FLIGHT,
        "every ending is held while the queue has no room"
    );

    // The shim reads again.
    let mut shown = drain(&mut outputs);
    gateway.turn(first.number, &mut first.transport, false);
    shown.extend(drain(&mut outputs));

    let (endings, refused) = endings_and_refusals(&shown);
    let taken: Vec<u64> = asked
        .iter()
        .copied()
        .filter(|id| !refused.contains(id))
        .collect();
    assert_eq!(taken.len(), GATEWAY_PAGE_ASKS_IN_FLIGHT);
    assert_eq!(
        taken.len() + refused.len(),
        asked.len(),
        "every ask not taken was told so"
    );
    let deadline_passed = PageEnd::Failed {
        reason: PageFailureReason::DeadlinePassed,
    };
    for id in &taken {
        assert_eq!(
            endings.get(id),
            Some(&vec![deadline_passed.clone()]),
            "ask {id} gets exactly one ending"
        );
    }
    assert!(
        refused.iter().all(|id| !endings.contains_key(id)),
        "an ask not taken is owed no ending"
    );
    assert_eq!(gateway.stats().owed_outputs_waiting, 0);
    assert_eq!(gateway.stats().outputs_dropped_at_ceiling, 0);
}

/// As above, and then the connection is lost while every ending is held, so
/// its loss is held behind them. No new connection is dialled. The shim
/// reads again and a turn runs for the lost connection: every held ending,
/// then the loss, reaches the screen before any redial.
#[test]
fn gateway_queue_held_endings_and_the_loss_reach_the_screen_with_no_connection() {
    let clock = HandSetClock::starting_at_zero();
    let (mut gateway, mut outputs) = GatewayLink::new(clock.clone(), NegativeControls::none());
    let mut first = connect(&mut gateway);
    let (asked, _) =
        every_ask_taken_expires_into_a_full_queue(&clock, &mut gateway, &mut first, &outputs);
    gateway.push_command(GatewayCommand::AbandonConnection);
    gateway.turn(first.number, &mut first.transport, false);
    assert_eq!(gateway.current_connection(), None, "no connection now");
    assert_eq!(
        gateway.stats().owed_outputs_waiting,
        GATEWAY_PAGE_ASKS_IN_FLIGHT + 1,
        "every ending and the loss are held"
    );

    // The shim reads; the old connection's binding runs one last turn.
    let mut shown = drain(&mut outputs);
    gateway.turn(first.number, &mut first.transport, false);
    shown.extend(drain(&mut outputs));
    assert_eq!(gateway.current_connection(), None, "nothing was redialled");
    assert_eq!(gateway.stats().owed_outputs_waiting, 0);

    let (endings, refused) = endings_and_refusals(&shown);
    let deadline_passed = PageEnd::Failed {
        reason: PageFailureReason::DeadlinePassed,
    };
    let taken: Vec<u64> = asked
        .iter()
        .copied()
        .filter(|id| !refused.contains(id))
        .collect();
    assert_eq!(taken.len(), GATEWAY_PAGE_ASKS_IN_FLIGHT);
    for id in &taken {
        assert_eq!(
            endings.get(id),
            Some(&vec![deadline_passed.clone()]),
            "ask {id} gets exactly one ending with no connection"
        );
    }
    let last_ending = shown
        .iter()
        .rposition(|output| matches!(output, GatewayOutput::PageEnded { .. }));
    let loss = shown.iter().position(|output| {
        matches!(output, GatewayOutput::ConnectionLost { connection } if *connection == first.number)
    });
    assert!(
        loss.is_some(),
        "the loss reaches the screen with no connection"
    );
    assert!(
        loss > last_ending,
        "the loss comes after the endings held before it"
    );
}

/// Through the gateway handle and a binding's side: every ask taken expires
/// into a full queue, then the connection closes (the binding's close
/// callback) holding 64 endings and the loss. After that nothing drives the
/// link: no turn, no read, no explicit delivery call. The shim only takes
/// outputs, and that alone delivers every ending, then the loss.
#[test]
fn gateway_queue_the_shims_reading_alone_delivers_held_endings_and_the_loss_after_close() {
    let clock = HandSetClock::starting_at_zero();
    let (handle, mut outputs) = GatewayHandle::new(clock.clone(), NegativeControls::none());
    let (mut gateway, mut first) = connect_through_the_handle(&handle);
    let (asked, _) =
        every_ask_taken_expires_into_a_full_queue(&clock, &mut gateway, &mut first, &outputs);
    assert_eq!(
        handle.stats().owed_outputs_waiting,
        GATEWAY_PAGE_ASKS_IN_FLIGHT
    );

    // The transport closes: the binding reports it, and then stops.
    gateway.side.on_closed();
    let lost = first.number;
    drop(gateway);
    drop(first);
    assert_eq!(handle.current_connection(), None);

    // The shim reads, and does nothing else.
    let shown = drain(&mut outputs);
    assert_eq!(handle.current_connection(), None, "nothing was redialled");
    assert_eq!(handle.stats().owed_outputs_waiting, 0, "nothing is held");

    let (endings, refused) = endings_and_refusals(&shown);
    let taken: Vec<u64> = asked
        .iter()
        .copied()
        .filter(|id| !refused.contains(id))
        .collect();
    assert_eq!(taken.len(), GATEWAY_PAGE_ASKS_IN_FLIGHT);
    let deadline_passed = PageEnd::Failed {
        reason: PageFailureReason::DeadlinePassed,
    };
    for id in &taken {
        assert_eq!(
            endings.get(id),
            Some(&vec![deadline_passed.clone()]),
            "ask {id} gets exactly one ending from the shim's reading alone"
        );
    }
    let last_ending = shown
        .iter()
        .rposition(|output| matches!(output, GatewayOutput::PageEnded { .. }));
    let loss = shown.iter().position(
        |output| matches!(output, GatewayOutput::ConnectionLost { connection } if *connection == lost),
    );
    assert!(loss.is_some(), "the loss reaches the shim");
    assert!(
        loss > last_ending,
        "the loss comes after the endings held before it"
    );
}

/// Answers, with `items`, every page the gateway has asked for and the test
/// has not answered yet, then reads and turns.
fn answer_new_asks(
    gateway: &mut GatewayLink,
    connection: &mut Connection,
    answered: &mut BTreeSet<u64>,
    items: &[RouterFrame],
) {
    let new_asks: Vec<u64> = connection
        .asked()
        .keys()
        .map(|request| request.0)
        .filter(|id| !answered.contains(id))
        .collect();
    for id in new_asks {
        connection.answer(RequestId(id), items);
        answered.insert(id);
    }
    step(gateway, connection);
}

/// 300 pages of 64 empty items each are asked one after another while the
/// shim does not read. A queued page is charged each item's slot, so the
/// queue stops taking pages long before all 300 are shown: pages wait,
/// the queue stays within its ceiling and the gateway within 3 MiB. Once
/// the shim reads again, every page is shown once.
#[test]
fn gateway_queue_pages_of_empty_items_are_charged_their_slots_and_wait_for_the_shim() {
    let clock = HandSetClock::starting_at_zero();
    let (mut gateway, mut outputs) = GatewayLink::new(clock, NegativeControls::none());
    let mut first = connect(&mut gateway);
    let empty_items = vec![item(0, 0); 64];
    let pages = 300u64;
    let mut answered = BTreeSet::new();
    let mut largest = 0;
    for id in 1..=pages {
        gateway.push_command(GatewayCommand::RequestPage(page(id, "a")));
        gateway.turn(first.number, &mut first.transport, false);
        answer_new_asks(&mut gateway, &mut first, &mut answered, &empty_items);
        largest = largest.max(outputs.queued_bytes());
    }
    let held = gateway.stats().clone();
    let shown_while_undrained = held.publications.len();
    let slot_storage = shown_while_undrained * 64 * std::mem::size_of::<RouterFrame>();
    println!(
        "{shown_while_undrained} of {pages} pages queued while the shim did not read: \
         {} B queued ({slot_storage} B of item slots), largest {largest} B \
         (ceiling {GATEWAY_OUTPUT_QUEUE_BYTES} B), tracked peak {} B",
        outputs.queued_bytes(),
        held.peak_tracked_bytes
    );
    assert!(
        (shown_while_undrained as u64) < pages,
        "the queue holds pages back once their slots fill it"
    );
    assert!(
        outputs.queued_bytes() >= slot_storage,
        "the queue counts the item slots it holds"
    );
    assert!(largest <= GATEWAY_OUTPUT_QUEUE_BYTES);
    assert!(held.peak_tracked_bytes <= GATEWAY_TRACKED_MEMORY_BYTES);

    // The shim reads again: every ask the gateway took is shown, once; an
    // ask past the in-flight limit (pages waiting for the shim count) was
    // refused and is never shown.
    let mut shown = Vec::new();
    for _ in 0..1_000 {
        shown.extend(drain(&mut outputs));
        if gateway.stats().publications.len() == answered.len()
            && first.asked().len() == answered.len()
        {
            break;
        }
        gateway.turn(first.number, &mut first.transport, false);
        answer_new_asks(&mut gateway, &mut first, &mut answered, &empty_items);
    }
    shown.extend(drain(&mut outputs));
    let (_, refused) = endings_and_refusals(&shown);
    println!("{} asks refused at the in-flight limit", refused.len());
    for id in 1..=pages {
        let publications = publications_of(&shown, id);
        if refused.contains(&id) {
            assert!(publications.is_empty(), "refused ask {id} is never shown");
        } else {
            assert_eq!(publications.len(), 1, "page {id} is shown once");
            assert_eq!(publications[0].1.len(), 64);
        }
    }
    assert_eq!(
        answered.len() + refused.len(),
        usize::try_from(pages).unwrap(),
        "every ask was taken and shown, or refused"
    );
}
