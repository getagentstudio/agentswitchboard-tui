//! V8 at the socket boundaries: exact body sizes and clean endings, source
//! release time apart from transport renewal time, and each window profile
//! completing a stalled page once with its effective settings recorded.

use agentstudio_link_quiche::{
    DaemonCommand, GatewayCommand, GatewayOutput, NegativeControls, WindowProfile,
};
use agentstudio_link_wire::wire_limits::{MAX_LINK_BODY_BYTES, RELEASE_TIME};
use agentstudio_link_wire::{
    ConnectionNumber, FramingError, LinkFrame, LinkMessage, PageEnd, PageFailureReason, RequestId,
    WireVersion, encode_link_frame,
};
use std::time::Duration;

use crate::socket_harness::{LinkPair, ScriptedSessions, assert_memory, focus, item, newest_page};

/// How often the renewal is checked: the run clock's own step.
const RENEWAL_POLL: Duration = Duration::from_millis(1);

fn page_bytes(messages: Vec<LinkMessage>) -> Vec<u8> {
    messages
        .into_iter()
        .flat_map(|message| {
            encode_link_frame(&LinkFrame {
                version: WireVersion(1),
                connection: ConnectionNumber(1),
                message,
            })
            .unwrap()
        })
        .collect()
}

async fn raw_pair() -> LinkPair {
    let mut source = ScriptedSessions::default();
    source.raw_sessions.push("raw".to_owned());
    let mut pair = LinkPair::start(
        source,
        WindowProfile::Narrow,
        NegativeControls::none(),
        NegativeControls::none(),
    )
    .await;
    pair.hello_accepted().await;
    pair
}

async fn raw_page(pair: &mut LinkPair, id: u64, bytes: Vec<u8>, fin: bool) {
    pair.send(GatewayCommand::RequestPage(newest_page(
        id,
        "raw",
        &focus(1, "raw"),
    )));
    pair.reads_started(&[RequestId(id)]).await;
    pair.daemon.send(DaemonCommand::RawPageBytes {
        request: RequestId(id),
        bytes,
        fin,
    });
}

async fn frame_refusal(pair: &mut LinkPair) -> Option<FramingError> {
    pair.expect(|output| match output {
        GatewayOutput::FrameRefused(error) => Some(error.clone()),
        _ => None,
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v8_a_516_kib_body_is_read_whole_and_one_byte_more_is_refused_before_memory() {
    // Exactly 516 KiB after the length: read whole (the layered limits let
    // it through); its content is not a valid page frame, so the page fails
    // its check and nothing is shown.
    let mut pair = raw_pair().await;
    let mut exact = u32::try_from(MAX_LINK_BODY_BYTES)
        .unwrap()
        .to_be_bytes()
        .to_vec();
    exact.extend(std::iter::repeat_n(0u8, MAX_LINK_BODY_BYTES));
    raw_page(&mut pair, 1, exact, true).await;
    let refusal = frame_refusal(&mut pair).await;
    assert!(
        !matches!(refusal, Some(FramingError::OversizedLinkBody { .. })),
        "516 KiB is within the limit: {refusal:?}"
    );
    assert!(
        pair.gateway.stats().peak_tracked_bytes >= MAX_LINK_BODY_BYTES,
        "the whole body was set aside and read"
    );
    assert!(pair.gateway.stats().publications.is_empty());

    let mut pair = raw_pair().await;
    let mut over = (u32::try_from(MAX_LINK_BODY_BYTES).unwrap() + 1)
        .to_be_bytes()
        .to_vec();
    over.extend(std::iter::repeat_n(0u8, 32 * 1024));
    raw_page(&mut pair, 2, over, false).await;
    assert_eq!(
        frame_refusal(&mut pair).await,
        Some(FramingError::OversizedLinkBody {
            declared: MAX_LINK_BODY_BYTES + 1
        })
    );
    assert!(
        pair.gateway.stats().peak_tracked_bytes < MAX_LINK_BODY_BYTES,
        "refused before memory was set aside: peak {}",
        pair.gateway.stats().peak_tracked_bytes
    );
    assert!(pair.gateway.stats().publications.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v8_only_an_ending_then_a_clean_finish_shows_a_page() {
    let mut pair = raw_pair().await;
    let item_frame = item(7, 4_000);
    let whole = || {
        page_bytes(vec![
            LinkMessage::PageItem(item_frame.clone()),
            LinkMessage::PageEnd(PageEnd::Whole {
                as_of: 9,
                item_count: 1,
            }),
        ])
    };
    // Clean: the ending frame, then a clean finish.
    raw_page(&mut pair, 1, whole(), true).await;
    let page = pair.published(1).await.expect("a clean page is shown");
    assert_eq!(page.items, vec![item_frame.clone()], "byte for byte");

    // Bytes after the ending frame: nothing of it is shown.
    let mut trailing = whole();
    trailing.push(0);
    raw_page(&mut pair, 2, trailing, true).await;
    assert_eq!(
        pair.ended(2).await,
        Some(PageEnd::Failed {
            reason: PageFailureReason::BadFrame
        })
    );

    // The ending frame with no clean finish (a reset): nothing shown. The
    // reset goes once the gateway has read the ending frame.
    let endings_read = pair.gateway.stats().page_endings_read;
    raw_page(&mut pair, 3, whole(), false).await;
    pair.wait_until("the gateway read page 3's ending frame", |pair| {
        pair.gateway.stats().page_endings_read > endings_read
    })
    .await;
    pair.daemon.send(DaemonCommand::ResetPage {
        request: RequestId(3),
    });
    assert_eq!(
        pair.ended(3).await,
        Some(PageEnd::Failed {
            reason: PageFailureReason::BadFrame
        })
    );
    let publications = pair.gateway.stats().publications;
    assert_eq!(publications.get(&RequestId(1)), Some(&1));
    assert_eq!(publications.get(&RequestId(2)), None);
    assert_eq!(publications.get(&RequestId(3)), None);
}

/// Source release, transport renewal and the next page's publication, each
/// timed on its own. On the tight-shared windows (64 KiB per stream,
/// 192 KiB per connection) three stalled pages hold the whole connection
/// allowance, so a fourth page's bytes can leave the daemon only once the
/// gateway's library has accounted cancelled streams and renewed. quiche
/// renews when less than half its window is left (`flowcontrol.rs:95`):
/// one cancelled stream (64 KiB) is not enough, the second is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v8_source_release_time_and_transport_renewal_time_are_reported_apart() {
    let source = ScriptedSessions::default().with_page("a", vec![100_000, 100_000]);
    let mut pair = LinkPair::start(
        source,
        WindowProfile::TightShared,
        NegativeControls::none(),
        NegativeControls::none(),
    )
    .await;
    println!("settings receipt: {}", pair.receipt.summary());
    pair.hello_accepted().await;
    let screen = focus(1, "a");
    for id in 1..=3 {
        pair.send(GatewayCommand::PausePageReading(RequestId(id)));
        pair.send(GatewayCommand::RequestPage(newest_page(id, "a", &screen)));
    }
    pair.reads_started(&[RequestId(1), RequestId(2), RequestId(3)])
        .await;
    // The fourth waits for a reading place, while the three stalled pages
    // hold the whole connection allowance.
    pair.send(GatewayCommand::RequestPage(newest_page(4, "a", &screen)));
    pair.wait_until(
        "page 4 is taken and waits while pages 1 to 3 hold the allowance",
        |pair| {
            let stats = pair.gateway.stats();
            stats.page_request_bodies == 4
                && stats.pages_reading == 3
                && pair.window_filled(&[RequestId(1), RequestId(2), RequestId(3)])
        },
    )
    .await;
    pair.send(GatewayCommand::CancelPage(RequestId(1)));
    pair.reads_started(&[RequestId(4)]).await;
    // Page 4 is asked and its read started, but the allowance has not come
    // back: the transport accepts none of page 4's bytes, even once the
    // daemon has let go of page 1's read.
    let page_four_accepted = |pair: &LinkPair| {
        pair.daemon
            .stats()
            .history_bytes_accepted
            .get(&RequestId(4))
            .copied()
            .unwrap_or(0)
    };
    let blocked = page_four_accepted(&pair);
    pair.wait_until("the daemon let go of page 1's read", |pair| {
        pair.source
            .lock()
            .unwrap()
            .cancelled
            .contains(&RequestId(1))
    })
    .await;
    assert_eq!(
        page_four_accepted(&pair),
        blocked,
        "with the connection allowance spent, the transport accepts none of page 4"
    );
    // Every time below is on the run's one clock, which the source also
    // stamps its cancellations with.
    let cancelled = pair.clock().now();
    pair.send(GatewayCommand::CancelPage(RequestId(2)));
    // Transport-accepted renewal: the first of page 4's bytes that
    // `stream_send` returns as written, once the second cancel has let the
    // gateway's library renew the connection allowance. Checked every
    // millisecond, the clock's step, so it is timed apart from publication.
    pair.wait_until_checking_every("the allowance came back", RENEWAL_POLL, |pair| {
        page_four_accepted(pair) > blocked
    })
    .await;
    let renewal = pair.elapsed_since(cancelled);
    pair.published(4).await.expect("the next page completes");
    let shown = pair.elapsed_since(cancelled);
    pair.wait_until("the source read is cancelled", |pair| {
        pair.source
            .lock()
            .unwrap()
            .cancelled_at
            .contains_key(&RequestId(2))
    })
    .await;
    let released_at = pair.source.lock().unwrap().cancelled_at[&RequestId(2)];
    let release = Duration::from_millis(
        released_at
            .as_millis()
            .saturating_sub(cancelled.as_millis()),
    );
    println!(
        "from the cancel: source release {release:?} (A9 bound {RELEASE_TIME:?}); \
         transport-accepted renewal (page 4's first bytes accepted, {blocked} B before) \
         {renewal:?}; next 200 KB page shown {shown:?}"
    );
    assert!(
        release <= RELEASE_TIME,
        "the scripted read is cancelled within the release time"
    );
    assert!(
        renewal < shown,
        "renewal is timed apart from the page's transfer and publication"
    );
    assert_memory(&pair);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v8_each_window_profile_completes_a_stalled_page_once_and_records_its_settings() {
    for profile in [
        WindowProfile::Narrow,
        WindowProfile::Wide,
        WindowProfile::TightShared,
    ] {
        let source = ScriptedSessions::default().with_page("a", vec![100_000, 100_000]);
        let mut pair = LinkPair::start(
            source,
            profile,
            NegativeControls::none(),
            NegativeControls::none(),
        )
        .await;
        println!("settings receipt: {}", pair.receipt.summary());
        assert!(pair.receipt.is_bbr_v2_with_fixed_windows());
        pair.hello_accepted().await;
        pair.send(GatewayCommand::PausePageReading(RequestId(1)));
        pair.send(GatewayCommand::RequestPage(newest_page(
            1,
            "a",
            &focus(1, "a"),
        )));
        pair.reads_started(&[RequestId(1)]).await;
        // Stalled: the daemon is blocked on the window, or, where the window
        // is wider than the page, has written all of it unread.
        pair.wait_until("the unread page stalls the daemon", |pair| {
            pair.window_filled(&[RequestId(1)])
                || pair
                    .daemon
                    .stats()
                    .page_finishes
                    .iter()
                    .any(|finish| finish.request == RequestId(1))
        })
        .await;
        pair.send(GatewayCommand::ResumePageReading(RequestId(1)));
        // `published` waits within the outcome limit on the run's clock.
        assert!(
            pair.published(1).await.is_some(),
            "{profile:?}: the stalled page completes"
        );
        // A later page asked and shown on the same connection: anything
        // more about page 1 would have reached the gateway before it.
        pair.send(GatewayCommand::RequestPage(newest_page(
            2,
            "a",
            &focus(1, "a"),
        )));
        assert!(
            pair.published(2).await.is_some(),
            "{profile:?}: a later page is shown"
        );
        assert_eq!(
            pair.gateway.stats().publications.get(&RequestId(1)),
            Some(&1),
            "{profile:?}: published once"
        );
    }
}
