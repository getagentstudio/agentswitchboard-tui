//! F12 under pressure: an ask at or below the folded replay floor is always
//! told `BelowReplayFloor` (R17), however many asks are in flight and however
//! full the queue to the screen is, while an exact replay stays silent (V5),
//! nothing is asked of the daemon, and the gateway stays within 3 MiB (R14).
//! Driven through `gateway_harness`.

use agentstudio_link_core::PageAskRefusal;
use agentstudio_link_quiche::{
    GatewayCommand, GatewayHandle, GatewayLink, GatewayOutput, GatewayOutputs,
    HELD_FLOOR_REFUSALS_MAX, NegativeControls,
};
use agentstudio_link_wire::wire_limits::{
    GATEWAY_OUTPUT_QUEUE_BYTES, GATEWAY_PAGE_ASKS_IN_FLIGHT, GATEWAY_TRACKED_MEMORY_BYTES,
};
use agentstudio_link_wire::{PageEnd, RequestId};

use crate::gateway_harness::{
    Connection, DrivenGateway, HandSetClock, connect, connect_through_the_handle, drain, item,
    publications_of, refused_control_reads,
};
use crate::turmoil_harness::page;

/// Never asked, at or below the floor `fold_the_floor` leaves.
const FLOOR_NUMBER: u64 = 11;
/// Asked, ended and kept in an exact range above the floor.
const EXACT_REPLAY: u64 = 14;
/// Fresh numbers far above everything `fold_the_floor` asked.
const FRESH_BASE: u64 = 1_000_000;

fn floor_refusal(request: u64) -> GatewayOutput {
    GatewayOutput::PageAskRefused {
        request: RequestId(request),
        reason: PageAskRefusal::BelowReplayFloor,
    }
}

/// 1,282 requests with scattered even numbers 10 to 2,572 are asked,
/// answered and shown in order: 258 are forgotten and the lowest two ranges
/// fold into the floor 12, while 14 stays in an exact range.
fn fold_the_floor(
    gateway: &mut impl DrivenGateway,
    connection: &mut Connection,
    outputs: &mut GatewayOutputs,
) {
    let answer = [item(7, 100)];
    for index in 0..1_282u64 {
        let id = 10 + 2 * index;
        gateway.command(GatewayCommand::RequestPage(page(id, "a")));
        gateway.turn_on(connection);
        connection.answer(RequestId(id), &answer);
        gateway.read_on(connection);
        gateway.turn_on(connection);
        assert_eq!(publications_of(&drain(outputs), id).len(), 1);
    }
}

/// Control pressure, then fresh asks one per turn while the shim does not
/// read: 64 are taken and stay open, and the `AsksInFlight` refusals after
/// them fill the queue until it cannot take one more output.
fn fill_the_queue_at_the_ask_cap(
    gateway: &mut impl DrivenGateway,
    connection: &mut Connection,
    outputs: &GatewayOutputs,
) {
    let each = std::mem::size_of::<GatewayOutput>();
    refused_control_reads(gateway, connection, outputs);
    let mut next = FRESH_BASE;
    while GATEWAY_OUTPUT_QUEUE_BYTES - outputs.queued_bytes() >= each && next < FRESH_BASE + 5_000 {
        gateway.command(GatewayCommand::RequestPage(page(next, "a")));
        gateway.turn_on(connection);
        next += 1;
    }
    assert!(
        GATEWAY_OUTPUT_QUEUE_BYTES - outputs.queued_bytes() < each,
        "the queue cannot take one more output: {} B queued",
        outputs.queued_bytes()
    );
}

/// The folded floor, a queue that cannot take one more output and 64 asks
/// in flight, all at once. A never-asked number at the floor is refused with
/// its reason, held rather than dropped, and reaches the shim when it reads;
/// an exact replay asked beside it stays silent. Neither asks the daemon.
#[test]
fn floor_refusal_at_a_full_queue_and_the_ask_cap_is_held_and_reaches_the_shim() {
    let clock = HandSetClock::starting_at_zero();
    let (handle, mut outputs) = GatewayHandle::new(clock, NegativeControls::none());
    let (mut gateway, mut first) = connect_through_the_handle(&handle);
    fold_the_floor(&mut gateway, &mut first, &mut outputs);
    fill_the_queue_at_the_ask_cap(&mut gateway, &mut first, &outputs);
    let saturated = handle.stats();
    assert_eq!(saturated.page_request_bodies, GATEWAY_PAGE_ASKS_IN_FLIGHT);
    assert_eq!(saturated.owed_outputs_waiting, 0);
    assert_eq!(saturated.outputs_dropped_at_ceiling, 0);
    let asked_before = first.pages_asked();

    gateway.command(GatewayCommand::RequestPage(page(FLOOR_NUMBER, "a")));
    gateway.command(GatewayCommand::RequestPage(page(EXACT_REPLAY, "a")));
    gateway.turn_on(&mut first);

    let held = handle.stats();
    println!(
        "queue {} B (ceiling {GATEWAY_OUTPUT_QUEUE_BYTES} B), {} owed held, tracked peak {} B",
        outputs.queued_bytes(),
        held.owed_outputs_waiting,
        held.peak_tracked_bytes
    );
    assert_eq!(held.owed_outputs_waiting, 1, "the floor refusal is held");
    assert_eq!(held.outputs_dropped_at_ceiling, 0, "nothing was dropped");
    assert_eq!(first.pages_asked(), asked_before, "no daemon ask");
    assert_eq!(held.page_request_bodies, GATEWAY_PAGE_ASKS_IN_FLIGHT);
    assert!(held.peak_tracked_bytes <= GATEWAY_TRACKED_MEMORY_BYTES);

    // The shim reads: taking outputs alone delivers the held refusal.
    let shown = drain(&mut outputs);
    let about_the_two: Vec<&GatewayOutput> = shown
        .iter()
        .filter(|output| {
            matches!(output, GatewayOutput::PageAskRefused { request, .. }
                if request.0 == FLOOR_NUMBER || request.0 == EXACT_REPLAY)
        })
        .collect();
    assert_eq!(
        about_the_two,
        vec![&floor_refusal(FLOOR_NUMBER)],
        "11 is told BelowReplayFloor once; the replay of 14 is silent"
    );
    let after = handle.stats();
    assert_eq!(after.owed_outputs_waiting, 0);
    assert_eq!(after.outputs_dropped_at_ceiling, 0);
    assert_eq!(first.pages_asked(), asked_before, "still no daemon ask");
}

/// As above, but the screen keeps asking at the floor without reading:
/// `HELD_FLOOR_REFUSALS_MAX + 5` asks for 11, then a cancel. The most
/// refusals are held and the rest wait, with the cancel behind them, as
/// commands; nothing is dropped and the gateway stays within 3 MiB. The
/// shim's reading delivers what is held and wakes the binding, whose next
/// turn answers the asks that waited, in order, before the cancel.
#[test]
fn floor_asks_past_the_held_refusals_wait_for_the_shim_and_none_is_dropped() {
    let clock = HandSetClock::starting_at_zero();
    let (handle, mut outputs) = GatewayHandle::new(clock, NegativeControls::none());
    let (mut gateway, mut first) = connect_through_the_handle(&handle);
    fold_the_floor(&mut gateway, &mut first, &mut outputs);
    fill_the_queue_at_the_ask_cap(&mut gateway, &mut first, &outputs);
    let asked_before = first.pages_asked();

    let floor_asks = HELD_FLOOR_REFUSALS_MAX + 5;
    for _ in 0..floor_asks {
        gateway.command(GatewayCommand::RequestPage(page(FLOOR_NUMBER, "a")));
    }
    gateway.command(GatewayCommand::CancelPage(RequestId(FRESH_BASE)));
    gateway.turn_on(&mut first);

    let held = handle.stats();
    println!(
        "{floor_asks} floor asks: {} owed held, tracked peak {} B",
        held.owed_outputs_waiting, held.peak_tracked_bytes
    );
    assert_eq!(held.owed_outputs_waiting, HELD_FLOOR_REFUSALS_MAX);
    assert_eq!(held.outputs_dropped_at_ceiling, 0, "nothing was dropped");
    assert_eq!(
        held.page_request_bodies, GATEWAY_PAGE_ASKS_IN_FLIGHT,
        "the cancel waits behind the asks held back"
    );
    assert!(held.peak_tracked_bytes <= GATEWAY_TRACKED_MEMORY_BYTES);

    // The shim reads: the held refusals arrive, and the binding is woken.
    gateway.wake.borrow_and_update();
    let mut shown = drain(&mut outputs);
    assert!(
        gateway.wake.has_changed().unwrap(),
        "the shim's reading wakes the binding for the commands still waiting"
    );
    gateway.turn_on(&mut first);
    shown.extend(drain(&mut outputs));

    let refusals = shown
        .iter()
        .filter(|output| **output == floor_refusal(FLOOR_NUMBER))
        .count();
    assert_eq!(refusals, floor_asks, "every floor ask is told why");
    let last_refusal = shown
        .iter()
        .rposition(|output| *output == floor_refusal(FLOOR_NUMBER));
    let cancelled = shown.iter().position(|output| {
        *output
            == GatewayOutput::PageEnded {
                request: RequestId(FRESH_BASE),
                end: PageEnd::Cancelled,
            }
    });
    assert!(
        cancelled.is_some(),
        "the cancel ran once the asks were answered"
    );
    assert!(cancelled > last_refusal, "commands keep their order");
    let after = handle.stats();
    assert_eq!(after.owed_outputs_waiting, 0);
    assert_eq!(after.outputs_dropped_at_ceiling, 0);
    // The cancel frees a reading place, so one ask taken earlier starts on
    // the daemon; none of the floor asks does.
    assert_eq!(first.pages_asked(), asked_before + 1);
    assert!(
        !first.asked().contains_key(&RequestId(FLOOR_NUMBER)),
        "no daemon ask for 11"
    );
}

/// At 64 asks in flight with room in the queue: an exact replay and a
/// duplicate of an open ask stay silent, a number at the floor is told
/// `BelowReplayFloor` (not `AsksInFlight`), and only a fresh number is told
/// `AsksInFlight`. None of them asks the daemon or installs a body.
#[test]
fn at_the_ask_cap_a_replay_stays_silent_and_a_floor_number_is_told_its_own_reason() {
    let clock = HandSetClock::starting_at_zero();
    let (mut gateway, mut outputs) = GatewayLink::new(clock, NegativeControls::none());
    let mut first = connect(&mut gateway);
    fold_the_floor(&mut gateway, &mut first, &mut outputs);
    for offset in 0..GATEWAY_PAGE_ASKS_IN_FLIGHT as u64 {
        gateway.push_command(GatewayCommand::RequestPage(page(FRESH_BASE + offset, "a")));
        gateway.turn(first.number, &mut first.transport, false);
    }
    assert!(
        drain(&mut outputs).is_empty(),
        "64 asks taken, none refused"
    );
    assert_eq!(
        gateway.stats().page_request_bodies,
        GATEWAY_PAGE_ASKS_IN_FLIGHT
    );
    let asked_before = first.pages_asked();

    let past_the_cap = FRESH_BASE + 10_000;
    for id in [EXACT_REPLAY, FRESH_BASE, FLOOR_NUMBER, past_the_cap] {
        gateway.push_command(GatewayCommand::RequestPage(page(id, "a")));
    }
    gateway.turn(first.number, &mut first.transport, false);

    assert_eq!(
        drain(&mut outputs),
        vec![
            floor_refusal(FLOOR_NUMBER),
            GatewayOutput::PageAskRefused {
                request: RequestId(past_the_cap),
                reason: PageAskRefusal::AsksInFlight,
            },
        ],
        "only the floor number and the fresh number past the cap are told"
    );
    assert_eq!(first.pages_asked(), asked_before, "no daemon ask");
    assert_eq!(
        gateway.stats().page_request_bodies,
        GATEWAY_PAGE_ASKS_IN_FLIGHT,
        "no body installed"
    );
    assert!(gateway.stats().peak_tracked_bytes <= GATEWAY_TRACKED_MEMORY_BYTES);
}
