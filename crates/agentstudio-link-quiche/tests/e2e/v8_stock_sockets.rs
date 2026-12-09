//! V8: on real sockets a stalled or abandoned page never blocks control or
//! live text; exact sizes and clean endings hold.

use agentstudio_link_quiche::{
    DaemonCommand, GatewayCommand, GatewayOutput, NegativeControls, SourceEvent, WindowProfile,
};
use std::time::Duration;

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
    let mut largest_queue = 0;
    let mut largest_tracked = 0;
    let undrained_until = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < undrained_until {
        largest_queue = largest_queue.max(pair.outputs.queued_bytes());
        largest_tracked = largest_tracked.max(pair.gateway.stats().tracked_bytes);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let held = pair.gateway.stats();
    println!(
        "shim not reading for 3 s: {} of 11 pages handed on, largest queue {largest_queue} B \
         (ceiling {GATEWAY_OUTPUT_QUEUE_BYTES}), largest tracked {largest_tracked} B, peak {} B \
         (limit {GATEWAY_TRACKED_MEMORY_BYTES})",
        held.publications.len(),
        held.peak_tracked_bytes
    );
    assert!(largest_queue <= GATEWAY_OUTPUT_QUEUE_BYTES);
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
    let deadline = tokio::time::Instant::now() + agentstudio_link_wire::wire_limits::RELEASE_TIME;
    loop {
        let cancelled = pair.source.lock().unwrap().cancelled.clone();
        if cancelled.contains(&RequestId(1)) && cancelled.contains(&RequestId(2)) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the scripted reads were not cancelled within the release time: {cancelled:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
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
