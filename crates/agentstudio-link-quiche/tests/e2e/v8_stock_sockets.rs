#![expect(clippy::disallowed_methods, reason = "T-0368")]
//! V8: on real sockets a stalled or abandoned page never blocks control or
//! live text; exact sizes and clean endings hold.

use agentstudio_link_quiche::{
    DaemonCommand, GatewayCommand, GatewayOutput, NegativeControls, SourceEvent, WindowProfile,
};

use agentstudio_link_wire::wire_limits::{
    DAEMON_TRACKED_MEMORY_BYTES, GATEWAY_OUTPUT_QUEUE_BYTES, GATEWAY_TRACKED_MEMORY_BYTES,
    MAX_ITEM_BYTES,
};
use agentstudio_link_wire::{
    CURRENT_WIRE_VERSION, ConnectionNumber, EventNumber, LinkFrame, LinkMessage, PageEnd,
    PageQuery, PageRequest, RequestId, encode_link_frame,
};

use crate::socket_harness::{LinkPair, ScriptedSessions, focus, item, newest_page, session};

async fn product_pair(source: ScriptedSessions) -> LinkPair {
    let mut pair = LinkPair::start(
        source,
        WindowProfile::Narrow,
        NegativeControls::none(),
        NegativeControls::none(),
    )
    .await;
    assert!(
        pair.receipt.is_bbr_v2_with_fixed_windows(),
        "{}",
        pair.receipt.summary()
    );
    println!("settings receipt: {}", pair.receipt.summary());
    pair.hello_accepted().await;
    pair
}

fn assert_memory_within_limits(pair: &LinkPair) {
    let gateway = pair.gateway.stats();
    let daemon = pair.daemon.stats();
    println!(
        "tracked link memory: gateway peak {} B, daemon peak {} B",
        gateway.peak_tracked_bytes, daemon.peak_tracked_bytes
    );
    assert!(gateway.peak_tracked_bytes <= GATEWAY_TRACKED_MEMORY_BYTES);
    assert!(daemon.peak_tracked_bytes <= DAEMON_TRACKED_MEMORY_BYTES);
}

async fn published(pair: &mut LinkPair, id: u64) -> Option<agentstudio_link_wire::CheckedPage> {
    pair.expect(|output| match output {
        GatewayOutput::PagePublished { request, page, .. } if *request == RequestId(id) => {
            Some(page.clone())
        }
        _ => None,
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v8_a_384_kib_item_crosses_64_kib_windows_whole_and_byte_equal_on_bbr_v2() {
    let source = ScriptedSessions::default().with_page("a", vec![MAX_ITEM_BYTES, 1_000]);
    let mut pair = product_pair(source).await;
    let screen = focus(1, "a");
    pair.send(GatewayCommand::RequestPage(newest_page(1, "a", &screen)));
    let page = published(&mut pair, 1)
        .await
        .expect("the page is published");
    let expected = pair
        .source
        .lock()
        .unwrap()
        .expected_items("a", RequestId(1));
    assert_eq!(page.items, expected, "items byte for byte equal");
    assert_eq!(
        pair.gateway.stats().publications.get(&RequestId(1)),
        Some(&1)
    );
    assert_memory_within_limits(&pair);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v8_a_stalled_page_never_blocks_live_text_or_control_and_completes_on_local_room() {
    let source = ScriptedSessions::default().with_page("b", vec![200_000, 200_000, 100_000]);
    let mut pair = product_pair(source).await;
    let screen = focus(1, "a");
    pair.send(GatewayCommand::OpenFollow {
        session: session("a"),
        after: EventNumber(0),
        focus: screen.clone(),
    });
    // The page's consumer stops reading before the page arrives.
    pair.send(GatewayCommand::PausePageReading(RequestId(7)));
    pair.send(GatewayCommand::RequestPage(newest_page(7, "b", &screen)));
    pair.follow_open().await;
    pair.reads_started(&[RequestId(7)]).await;
    for event in 1..=60 {
        pair.daemon.send(DaemonCommand::Live {
            session: session("a"),
            event: SourceEvent {
                event: EventNumber(event),
                frame: item(event, 64),
            },
        });
    }
    let mut live = Vec::new();
    while live.len() < 60 {
        let next = pair
            .expect(|output| match output {
                GatewayOutput::LiveEvent { event, .. } => Some(event.0),
                _ => None,
            })
            .await;
        live.push(next.expect("live text keeps arriving behind a stalled page"));
    }
    assert_eq!(live, (1..=60).collect::<Vec<u64>>(), "in order, once");
    // A control message (a switch) still goes through: it is applied at
    // the daemon while the page is still blocked at the gateway.
    let switch_frame = encode_link_frame(&LinkFrame {
        version: CURRENT_WIRE_VERSION,
        connection: ConnectionNumber(1),
        message: LinkMessage::Switch(focus(2, "b")),
    })
    .unwrap();
    pair.send(GatewayCommand::Switch(focus(2, "b")));
    pair.wait_until("the daemon applied the switch", |pair| {
        pair.daemon.stats().applied_switch == Some(2)
    })
    .await;
    assert!(
        pair.gateway.stats().publications.is_empty(),
        "the switch arrived while the page was still blocked"
    );
    println!(
        "a {}-byte switch frame reached the daemon behind a blocked page",
        switch_frame.len()
    );
    // Room returns locally; the daemon has nothing new to send for it.
    pair.send(GatewayCommand::ResumePageReading(RequestId(7)));
    let page = published(&mut pair, 7)
        .await
        .expect("the stalled page completes after local room returns");
    assert_eq!(page.items.len(), 3);
    assert!(pair.gateway.stats().local_wake_reads > 0);
    assert_memory_within_limits(&pair);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v8_a_384_kib_live_item_arrives_whole_while_two_pages_are_being_read() {
    let source = ScriptedSessions::default().with_page("b", vec![200_000, 200_000]);
    let mut pair = product_pair(source).await;
    let screen = focus(1, "a");
    pair.send(GatewayCommand::OpenFollow {
        session: session("a"),
        after: EventNumber(0),
        focus: screen.clone(),
    });
    // Two pages are being read: their consumers hold them mid-page.
    for id in [1, 2] {
        pair.send(GatewayCommand::PausePageReading(RequestId(id)));
        pair.send(GatewayCommand::RequestPage(newest_page(id, "b", &screen)));
    }
    pair.follow_open().await;
    pair.reads_started(&[RequestId(1), RequestId(2)]).await;
    let large = item(1, MAX_ITEM_BYTES);
    pair.daemon.send(DaemonCommand::Live {
        session: session("a"),
        event: SourceEvent {
            event: EventNumber(1),
            frame: large.clone(),
        },
    });
    let arrived = pair
        .expect(|output| match output {
            GatewayOutput::LiveEvent { event, frame } if *event == EventNumber(1) => {
                Some(frame.clone())
            }
            _ => None,
        })
        .await
        .expect("the 384 KiB live item arrives");
    assert_eq!(arrived, large, "whole and byte for byte");
    assert!(
        pair.gateway.stats().publications.is_empty(),
        "both pages were still being read when it arrived"
    );
    for id in [1, 2] {
        pair.send(GatewayCommand::ResumePageReading(RequestId(id)));
    }
    let mut completed = Vec::new();
    while completed.len() < 2 {
        let request = pair
            .expect(|output| match output {
                GatewayOutput::PagePublished { request, .. } => Some(*request),
                _ => None,
            })
            .await
            .expect("both pages complete once room returns");
        completed.push(request);
    }
    completed.sort();
    assert_eq!(completed, vec![RequestId(1), RequestId(2)]);
    assert_memory_within_limits(&pair);
}

/// A page published while the shim has not taken it yet waits in the
/// queue to the screen, which counts in the gateway's tracked memory (A6)
/// until the shim takes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v8_the_queue_to_the_screen_counts_in_the_gateways_tracked_memory() {
    let source = ScriptedSessions::default().with_page("a", vec![300_000]);
    let mut pair = product_pair(source).await;
    pair.send(GatewayCommand::RequestPage(newest_page(
        1,
        "a",
        &focus(1, "a"),
    )));
    pair.wait_until("the page is published", |pair| {
        pair.gateway
            .stats()
            .publications
            .contains_key(&RequestId(1))
    })
    .await;
    // Not yet taken by the shim: it is in the queue and in the count.
    let waiting = pair.gateway.stats();
    assert!(
        pair.outputs.queued_bytes() >= 300_000,
        "the page waits in the queue: {} B",
        pair.outputs.queued_bytes()
    );
    assert!(
        waiting.tracked_bytes >= 300_000,
        "the queued page counts in the link's memory: {} B",
        waiting.tracked_bytes
    );
    let page = published(&mut pair, 1).await.expect("the shim takes it");
    assert_eq!(page.items.len(), 1);
    assert!(pair.outputs.queued_bytes() < 300_000, "taken off the queue");
    pair.wait_until("the count falls once the shim took the page", |pair| {
        pair.gateway.stats().tracked_bytes < 300_000
    })
    .await;
    assert_memory_within_limits(&pair);
}

/// A shim that stops taking outputs while eleven 300,000 B pages are asked:
/// together 3.3 MB, more than the gateway's 3 MiB. The queue to the screen
/// stays within its ceiling and the gateway's tracked memory within its
/// limit for as long as the shim does not read; once it reads again, every
/// page is shown once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v8_a_shim_that_stops_reading_holds_the_gateway_within_its_limit_until_it_drains() {
    let source = ScriptedSessions::default().with_page("a", vec![300_000]);
    let mut pair = product_pair(source).await;
    let screen = focus(1, "a");
    for id in 1..=11 {
        pair.send(GatewayCommand::RequestPage(newest_page(id, "a", &screen)));
    }
    // The gateway at rest with the shim not reading: the queue to the screen
    // has no room for another page, a checked page holds its room waiting
    // for it, and no page is being read. Nothing more enters the gateway
    // until the shim reads, however long that is.
    pair.wait_until("the gateway holds still for the shim", |pair| {
        let stats = pair.gateway.stats();
        pair.outputs.queued_bytes() + 300_000 > GATEWAY_OUTPUT_QUEUE_BYTES
            && stats.pages_waiting_for_the_screen >= 1
            && stats.pages_reading == 0
    })
    .await;
    let held = pair.gateway.stats();
    println!(
        "shim not reading, gateway at rest: {} of 11 pages handed on, {} waiting for the screen, \
         queue {} B (ceiling {GATEWAY_OUTPUT_QUEUE_BYTES}), tracked {} B, peak {} B \
         (limit {GATEWAY_TRACKED_MEMORY_BYTES})",
        held.publications.len(),
        held.pages_waiting_for_the_screen,
        pair.outputs.queued_bytes(),
        held.tracked_bytes,
        held.peak_tracked_bytes
    );
    assert!(pair.outputs.queued_bytes() <= GATEWAY_OUTPUT_QUEUE_BYTES);
    assert!(held.peak_tracked_bytes <= GATEWAY_TRACKED_MEMORY_BYTES);
    assert!(
        held.publications.len() < 11,
        "pages wait for the shim instead of piling up in the queue"
    );
    // The shim reads again: every page is shown, once.
    let mut shown = Vec::new();
    while shown.len() < 11 {
        let request = pair
            .expect(|output| match output {
                GatewayOutput::PagePublished { request, .. } => Some(*request),
                _ => None,
            })
            .await
            .unwrap_or_else(|| panic!("delivery resumes once the shim drains: {shown:?}"));
        shown.push(request.0);
    }
    shown.sort_unstable();
    assert_eq!(shown, (1..=11).collect::<Vec<u64>>());
    assert!(
        pair.gateway
            .stats()
            .publications
            .values()
            .all(|count| *count == 1)
    );
    assert_memory_within_limits(&pair);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v8_two_cancelled_pages_release_and_the_third_starts_without_waiting() {
    let source = ScriptedSessions::default().with_page("a", vec![200_000, 200_000]);
    let mut pair = product_pair(source).await;
    let screen = focus(1, "a");
    for id in [1, 2] {
        pair.send(GatewayCommand::PausePageReading(RequestId(id)));
        pair.send(GatewayCommand::RequestPage(newest_page(id, "a", &screen)));
    }
    pair.reads_started(&[RequestId(1), RequestId(2)]).await;
    pair.send(GatewayCommand::CancelPage(RequestId(1)));
    pair.send(GatewayCommand::CancelPage(RequestId(2)));
    for id in [1, 2] {
        let ended = pair
            .expect(|output| match output {
                GatewayOutput::PageEnded { request, end } if *request == RequestId(id) => {
                    Some(end.clone())
                }
                _ => None,
            })
            .await;
        assert_eq!(ended, Some(PageEnd::Cancelled));
    }
    pair.send(GatewayCommand::RequestPage(newest_page(3, "a", &screen)));
    assert!(published(&mut pair, 3).await.is_some(), "the third starts");
    let released = tokio::time::timeout(
        agentstudio_link_wire::wire_limits::RELEASE_TIME,
        pair.wait_until("the scripted reads are cancelled", |pair| {
            let source = pair.source.lock().unwrap();
            source.cancelled.contains(&RequestId(1)) && source.cancelled.contains(&RequestId(2))
        }),
    )
    .await;
    assert!(
        released.is_ok(),
        "the scripted reads were not cancelled within the release time: {:?}",
        pair.source.lock().unwrap().cancelled
    );
    assert_eq!(pair.gateway.stats().publications.get(&RequestId(1)), None);
    assert_eq!(pair.gateway.stats().publications.get(&RequestId(2)), None);
    assert_memory_within_limits(&pair);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v8_forty_requests_on_one_connection_are_all_served() {
    let source = ScriptedSessions::default().with_page("a", vec![4_000, 4_000]);
    let mut pair = product_pair(source).await;
    let screen = focus(1, "a");
    for id in 1..=40 {
        pair.send(GatewayCommand::RequestPage(newest_page(id, "a", &screen)));
        assert!(
            published(&mut pair, id).await.is_some(),
            "request {id} served (stream numbers are handed out again)"
        );
    }
    assert_eq!(pair.gateway.stats().publications.len(), 40);
    assert_memory_within_limits(&pair);
}

/// What each end keeps between pages once the last page finished.
#[derive(Debug, PartialEq, Eq)]
struct Retained {
    daemon_streams: usize,
    daemon_page_sessions: usize,
    daemon_records: (usize, usize, usize),
    daemon_tracked_bytes: usize,
    gateway_tracked_bytes: usize,
}

/// Serves pages `from..=to` one after another, then waits until the daemon
/// let go of every finished page stream and the gateway counted its memory
/// once more, and reads what each end keeps.
async fn serve_in_a_row(pair: &mut LinkPair, from: u64, to: u64) -> Retained {
    let screen = focus(1, "a");
    for id in from..=to {
        pair.send(GatewayCommand::RequestPage(newest_page(id, "a", &screen)));
        assert!(published(pair, id).await.is_some(), "request {id} served");
    }
    pair.wait_until("the daemon holds only its control stream", |pair| {
        pair.daemon.stats().streams_held == 1
    })
    .await;
    // The gateway's tracked bytes are counted at the end of its turns; taking
    // the last page off the queue to the screen does not count them again.
    // A local-wake read starts a whole turn, counted under the link's lock,
    // so one that starts after this point counts the queue the shim emptied.
    let local_reads = pair.gateway.stats().local_wake_reads;
    pair.wait_until("the gateway counted again", |pair| {
        pair.gateway.stats().local_wake_reads > local_reads
    })
    .await;
    let daemon = pair.daemon.stats();
    Retained {
        daemon_streams: daemon.streams_held,
        daemon_page_sessions: daemon.page_sessions_held,
        daemon_records: (
            daemon.offered_order.len(),
            daemon.history_bytes_accepted.len(),
            daemon.page_finishes.len(),
        ),
        daemon_tracked_bytes: daemon.tracked_bytes,
        gateway_tracked_bytes: pair.gateway.stats().tracked_bytes,
    }
}

/// R14 over a long-lived connection: 1,100 pages one after another. Each end
/// lets go of a finished page's stream and session, and keeps its records
/// for checks at a fixed count, so what it holds and counts after page 1,100
/// is exactly what it held after page 1,050, both past the 1,024 records
/// kept: nothing grows with the number of pages served.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v8_eleven_hundred_pages_in_a_row_leave_each_end_holding_a_fixed_amount() {
    const RECORDS_KEPT: usize = 1024;
    let source = ScriptedSessions::default().with_page("a", vec![2_000, 2_000]);
    let mut pair = product_pair(source).await;
    let at_1050 = serve_in_a_row(&mut pair, 1, 1_050).await;
    let at_1100 = serve_in_a_row(&mut pair, 1_051, 1_100).await;
    println!("after 1,050 pages: {at_1050:?}; after 1,100: {at_1100:?}");
    assert_eq!(at_1100.daemon_streams, 1, "only the control stream is held");
    assert_eq!(
        at_1100.daemon_page_sessions, 0,
        "no finished page's session is held"
    );
    assert_eq!(
        at_1100.daemon_records,
        (RECORDS_KEPT, RECORDS_KEPT, RECORDS_KEPT),
        "the records for checks stop at their cap"
    );
    assert!(
        pair.daemon.stats().history_writes_unrecorded > 0,
        "history writes past the cap are counted, not kept"
    );
    assert_eq!(at_1100, at_1050, "nothing grew over the last 50 pages");
    assert!(at_1100.daemon_tracked_bytes <= DAEMON_TRACKED_MEMORY_BYTES);
    assert_eq!(
        pair.gateway.stats().publications.len(),
        RECORDS_KEPT.min(1_100)
    );
    assert_memory_within_limits(&pair);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v8_a_newer_search_stops_the_older_one() {
    let source = ScriptedSessions::default().with_page("a", vec![150_000, 150_000]);
    let mut pair = product_pair(source).await;
    let screen = focus(1, "a");
    let search = |id: u64, text: &str| PageRequest {
        request_id: RequestId(id),
        session: session("a"),
        query: PageQuery::Search {
            text: text.to_owned(),
        },
        focus: screen.clone(),
    };
    pair.send(GatewayCommand::PausePageReading(RequestId(1)));
    pair.send(GatewayCommand::RequestPage(search(1, "build")));
    pair.send(GatewayCommand::RequestPage(search(2, "builds")));
    let older = pair
        .expect(|output| match output {
            GatewayOutput::PageEnded { request, end } if *request == RequestId(1) => {
                Some(end.clone())
            }
            _ => None,
        })
        .await;
    assert_eq!(older, Some(PageEnd::Cancelled));
    assert!(published(&mut pair, 2).await.is_some());
    assert_eq!(pair.gateway.stats().publications.get(&RequestId(1)), None);
}
