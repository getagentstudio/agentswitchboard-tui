//! What the gateway remembers about requests that ended (F12, V5, R14):
//! after thousands of requests a replay is still refused with nothing asked
//! of the daemon, a number never asked is still taken, a number at the folded
//! floor is told why, and the gateway's memory stops growing. Driven through
//! `gateway_harness`.

use agentstudio_link_core::PageAskRefusal;
use agentstudio_link_core::page_table::REMEMBERED_ENDED_REQUESTS;
use agentstudio_link_quiche::{GatewayCommand, GatewayLink, GatewayOutput, NegativeControls};
use agentstudio_link_wire::RequestId;
use agentstudio_link_wire::wire_limits::GATEWAY_TRACKED_MEMORY_BYTES;

use crate::gateway_harness::{HandSetClock, connect, drain, item, publications_of, step};
use crate::turmoil_harness::page;

/// F12 at the cap: 1,282 requests with scattered even numbers 10 to 2,572
/// are asked, answered and shown in order, so 258 are forgotten and the
/// lowest two fold into the floor 12. A never-asked 11 asks nothing of the
/// daemon and the screen is told why (R17); an exact replay of 14 asks
/// nothing and shows nothing (V5); a never-asked 13 is asked and shown once;
/// the gateway stays within 3 MiB (R14).
#[test]
fn remembered_requests_at_the_folded_floor_a_lower_number_is_refused_with_its_reason() {
    let clock = HandSetClock::starting_at_zero();
    let (mut gateway, mut outputs) = GatewayLink::new(clock, NegativeControls::none());
    let mut first = connect(&mut gateway);
    let answer = [item(7, 100)];
    for index in 0..1_282u64 {
        let id = 10 + 2 * index;
        gateway.push_command(GatewayCommand::RequestPage(page(id, "a")));
        gateway.turn(first.number, &mut first.transport, false);
        first.answer(RequestId(id), &answer);
        step(&mut gateway, &mut first);
        assert_eq!(publications_of(&drain(&mut outputs), id).len(), 1);
    }

    // A never-asked number at or below the floor: refused, with its reason.
    let asked_before = first.pages_asked();
    gateway.push_command(GatewayCommand::RequestPage(page(11, "a")));
    gateway.turn(first.number, &mut first.transport, false);
    assert_eq!(first.pages_asked(), asked_before, "no daemon ask for 11");
    assert_eq!(gateway.stats().page_request_bodies, 0, "no body installed");
    assert_eq!(
        drain(&mut outputs),
        vec![GatewayOutput::PageAskRefused {
            request: RequestId(11),
            reason: PageAskRefusal::BelowReplayFloor,
        }],
        "the screen is told why 11 was not taken"
    );

    // An exact replay kept in a range: refused silently.
    gateway.push_command(GatewayCommand::RequestPage(page(14, "a")));
    gateway.turn(first.number, &mut first.transport, false);
    first.answer_if_asked(RequestId(14), &answer);
    step(&mut gateway, &mut first);
    assert_eq!(first.pages_asked(), asked_before, "no daemon ask for 14");
    assert!(
        drain(&mut outputs).is_empty(),
        "a replay is dropped without a word"
    );

    // A never-asked number above the floor: taken and shown once.
    gateway.push_command(GatewayCommand::RequestPage(page(13, "a")));
    gateway.turn(first.number, &mut first.transport, false);
    assert_eq!(first.pages_asked(), asked_before + 1, "13 is asked");
    first.answer(RequestId(13), &answer);
    step(&mut gateway, &mut first);
    assert_eq!(
        publications_of(&drain(&mut outputs), 13),
        vec![(first.number, answer.to_vec())]
    );
    let stats = gateway.stats();
    assert!(stats.peak_tracked_bytes <= GATEWAY_TRACKED_MEMORY_BYTES);
    println!(
        "after 1,282 scattered requests: tracked {} B, peak {} B",
        stats.tracked_bytes, stats.peak_tracked_bytes
    );
}

/// F12: requests 2 to 1,026 are asked, answered and shown in order, so
/// request 2 is forgotten in full. Request 1, never asked before, is still
/// asked of the daemon and shown once; a replay of request 2 asks nothing
/// of the daemon and shows nothing again; the gateway stays within 3 MiB.
#[test]
fn remembered_requests_a_lower_number_never_asked_is_taken_while_a_forgotten_one_is_refused() {
    let clock = HandSetClock::starting_at_zero();
    let (mut gateway, mut outputs) = GatewayLink::new(clock, NegativeControls::none());
    let mut first = connect(&mut gateway);
    let answer = [item(7, 100)];
    for id in 2..=1_026u64 {
        gateway.push_command(GatewayCommand::RequestPage(page(id, "a")));
        gateway.turn(first.number, &mut first.transport, false);
        first.answer(RequestId(id), &answer);
        step(&mut gateway, &mut first);
        assert_eq!(publications_of(&drain(&mut outputs), id).len(), 1);
    }

    // Request 1, never asked: taken, asked of the daemon, shown once.
    let asked_before = first.pages_asked();
    gateway.push_command(GatewayCommand::RequestPage(page(1, "a")));
    gateway.turn(first.number, &mut first.transport, false);
    assert_eq!(
        first.pages_asked(),
        asked_before + 1,
        "request 1 is asked of the daemon"
    );
    first.answer(RequestId(1), &answer);
    step(&mut gateway, &mut first);
    let shown = drain(&mut outputs);
    assert_eq!(
        publications_of(&shown, 1),
        vec![(first.number, answer.to_vec())],
        "request 1 is shown once"
    );

    // Request 2, forgotten in full, replayed: refused.
    let asked_before = first.pages_asked();
    gateway.push_command(GatewayCommand::RequestPage(page(2, "a")));
    gateway.turn(first.number, &mut first.transport, false);
    first.answer_if_asked(RequestId(2), &answer);
    step(&mut gateway, &mut first);
    assert_eq!(
        first.pages_asked(),
        asked_before,
        "no daemon ask for a replay of a forgotten request"
    );
    let after_replay = drain(&mut outputs);
    assert!(
        after_replay.is_empty(),
        "nothing new for the screen: {after_replay:?}"
    );
    let stats = gateway.stats();
    assert_eq!(stats.page_request_bodies, 0);
    assert!(stats.peak_tracked_bytes <= GATEWAY_TRACKED_MEMORY_BYTES);
    println!(
        "after 1,026 requests: {} remembered, tracked {} B, peak {} B",
        stats.remembered_page_requests, stats.tracked_bytes, stats.peak_tracked_bytes
    );
}

/// 2,100 page requests asked, answered and shown one after another on one
/// connection: the gateway keeps no request body once a request ends, its
/// page machine and publication counters remember at most a fixed number of
/// requests, and its tracked memory stops growing. A recent request number
/// asked again is refused and nothing is asked of the daemon.
#[test]
fn remembered_requests_two_thousand_requests_in_a_row_keep_what_the_gateway_remembers_bounded() {
    let clock = HandSetClock::starting_at_zero();
    let (mut gateway, mut outputs) = GatewayLink::new(clock, NegativeControls::none());
    let mut first = connect(&mut gateway);
    let mut tracked_at_the_limit = None;
    for id in 1..=2_100u64 {
        gateway.push_command(GatewayCommand::RequestPage(page(id, "a")));
        gateway.turn(first.number, &mut first.transport, false);
        first.answer(RequestId(id), &[item(7, 100)]);
        step(&mut gateway, &mut first);
        let shown = drain(&mut outputs);
        assert_eq!(
            publications_of(&shown, id).len(),
            1,
            "request {id} is shown once"
        );
        let stats = gateway.stats();
        assert_eq!(
            stats.page_request_bodies, 0,
            "no body kept after request {id}"
        );
        assert!(stats.remembered_page_requests <= REMEMBERED_ENDED_REQUESTS);
        assert!(stats.publications.len() <= REMEMBERED_ENDED_REQUESTS);
        if id == 1_100 {
            gateway.turn(first.number, &mut first.transport, false);
            tracked_at_the_limit = Some(gateway.stats().tracked_bytes);
        }
    }
    gateway.turn(first.number, &mut first.transport, false);
    let stats = gateway.stats();
    println!(
        "after 2,100 requests: {} remembered, {} bodies, {} publication counters, tracked {} B \
         (at 1,100: {tracked_at_the_limit:?} B), peak {} B",
        stats.remembered_page_requests,
        stats.page_request_bodies,
        stats.publications.len(),
        stats.tracked_bytes,
        stats.peak_tracked_bytes
    );
    assert_eq!(stats.remembered_page_requests, REMEMBERED_ENDED_REQUESTS);
    assert_eq!(
        Some(stats.tracked_bytes),
        tracked_at_the_limit,
        "tracked memory stopped growing"
    );
    assert!(stats.peak_tracked_bytes <= GATEWAY_TRACKED_MEMORY_BYTES);

    // A recent number again: refused, nothing asked of the daemon.
    let asked_before = first.pages_asked();
    gateway.push_command(GatewayCommand::RequestPage(page(2_100, "a")));
    gateway.turn(first.number, &mut first.transport, false);
    assert_eq!(first.pages_asked(), asked_before);
    assert_eq!(
        gateway.stats().publications.get(&RequestId(2_100)),
        Some(&1)
    );
    assert!(drain(&mut outputs).is_empty(), "nothing new for the screen");

    // The first request, long forgotten in full, replayed: still refused.
    // Nothing is asked of the daemon, even if it were answered, and
    // nothing is shown a second time.
    gateway.push_command(GatewayCommand::RequestPage(page(1, "a")));
    gateway.turn(first.number, &mut first.transport, false);
    first.answer_if_asked(RequestId(1), &[item(7, 100)]);
    step(&mut gateway, &mut first);
    assert_eq!(
        first.pages_asked(),
        asked_before,
        "no daemon ask for a replayed, forgotten request number"
    );
    assert_eq!(gateway.stats().page_request_bodies, 0, "no body installed");
    let after_replay = drain(&mut outputs);
    assert_eq!(
        publications_of(&after_replay, 1),
        vec![],
        "request 1 is never shown a second time"
    );
    assert!(after_replay.is_empty(), "nothing new for the screen");
}
