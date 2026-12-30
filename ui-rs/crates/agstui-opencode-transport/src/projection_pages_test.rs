use super::SwitchboardTransport;
use crate::{
    ProjectionStoreBridge,
    opencode_transport::tests::{send, setup_with_backend},
    route_backend::Backend,
    scripted_pages::{ReadCounts, ScriptedPages},
};
use adapter_api::generated::{SessionID, V2Event};
use agentstudio_gateway_contract::observation_records::{
    Cursor, OrderedRecord, SessionObservation, TranscriptEvent,
};
use agstui_projection::ProjectionLimits;
use futures_util::poll;
use opencode_store::{Data, Window};
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::broadcast;

#[path = "page_history_hegel_test.rs"]
mod histories;

/// OpenCode's own store reading a scripted session through the transport.
struct Reader {
    transport: Arc<SwitchboardTransport>,
    backend: Arc<Backend>,
    bridge: ProjectionStoreBridge,
    events: broadcast::Receiver<bytes::Bytes>,
    id: SessionID,
}

impl Reader {
    fn new(newest: u64, unloaded_bound: usize, page_messages: u32) -> Self {
        let (mut transport, backend) = setup_with_backend(Backend {
            scripted_pages: Some(ScriptedPages::new(newest, unloaded_bound)),
            extra_sessions: 1,
            ..Default::default()
        });
        transport.limits = ProjectionLimits::new(
            400,
            4 * 1024 * 1024,
            page_messages,
            400 * 1024,
            600,
            256 * 1024,
        )
        .unwrap();
        let events = transport.events.subscribe();
        let transport = Arc::new(transport);
        Self {
            bridge: ProjectionStoreBridge::local(transport.clone()).unwrap(),
            transport,
            backend,
            events,
            id: "ses_demo".into(),
        }
    }

    async fn opened(newest: u64, unloaded_bound: usize, page_messages: u32) -> Self {
        let mut reader = Self::new(newest, unloaded_bound, page_messages);
        assert!(reader.transport.refresh_sessions().await);
        reader.bridge.open(reader.id.clone()).await.unwrap();
        reader
    }

    fn pages(&self) -> &ScriptedPages {
        self.backend.scripted_pages.as_ref().unwrap()
    }
    fn counts(&self) -> ReadCounts {
        self.pages().counts()
    }
    fn data(&self) -> &Data {
        self.bridge.data()
    }

    /// Hands the live events so far to the store, as the event route does.
    fn apply_events(&mut self) {
        while let Ok(frame) = self.events.try_recv() {
            let text = std::str::from_utf8(&frame).unwrap();
            let event: V2Event =
                serde_json::from_str(text.strip_prefix("data: ").unwrap()).unwrap();
            self.bridge.data().apply([event]);
        }
    }

    /// Saves message `number` and delivers it live, as an attached session's stream does.
    fn save(&mut self, number: u64) {
        let (sequence, item) = self.pages().save(number);
        let generation = self.transport.lock().generation;
        self.transport
            .apply_event(
                generation,
                SessionObservation::Live {
                    cursor: Cursor { epoch: 9, sequence },
                    record: OrderedRecord {
                        sequence,
                        event: TranscriptEvent::SessionItem { item },
                    },
                },
            )
            .unwrap();
        self.apply_events();
    }

    async fn older(&mut self) -> Result<(), String> {
        let result = self.bridge.older(0..1).await.map_err(|e| e.to_string());
        self.apply_events();
        result
    }

    /// `Home`: the first page in place of the loaded ones.
    async fn first(&mut self) -> Result<bool, String> {
        let read = self.data().message_window(&self.id, Window::First, None);
        let result = read.await.map_err(|e| e.to_string());
        self.apply_events();
        result
    }

    /// Drives `read` until the gateway has started `count` reads in all.
    async fn started_reads(&self, read: &mut (impl Future + Unpin), count: usize) {
        for _ in 0..1000 {
            assert!(poll!(&mut *read).is_pending(), "answered while held");
            if self.counts().started == count {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("the gateway was never asked");
    }

    /// The numbers the store shows, oldest first. Every one is next to its neighbour and
    /// shows its newest state.
    fn shown(&self) -> Vec<u64> {
        let rows: Vec<Value> = self.data().read(|state| {
            state
                .messages(&self.id)
                .iter()
                .map(|row| serde_json::to_value(row).unwrap())
                .collect()
        });
        let numbers: Vec<u64> = rows
            .iter()
            .filter(|row| row["type"] != "idle")
            .map(|row| {
                let id = row["id"].as_str().unwrap();
                let number = id.strip_prefix("saved:h:group:g").unwrap().parse().unwrap();
                assert_eq!(
                    row["content"][0]["text"],
                    self.pages().text(number),
                    "message {number} shows an old state"
                );
                number
            })
            .collect();
        assert!(
            numbers.windows(2).all(|pair| pair[1] == pair[0] + 1),
            "messages out of order: {numbers:?}"
        );
        numbers
    }
}

/// The result of a read nothing holds up any more, within a bounded number of task turns.
async fn settled<T>(read: &mut (impl Future<Output = T> + Unpin)) -> T {
    for _ in 0..1000 {
        if let std::task::Poll::Ready(result) = poll!(&mut *read) {
            return result;
        }
        tokio::task::yield_now().await;
    }
    panic!("the read is still waiting for the gateway")
}

async fn local(test: impl Future<Output = ()>) {
    tokio::task::LocalSet::new().run_until(test).await;
}

#[tokio::test]
async fn archived_chat_keeps_older_pages_without_starting_a_watch() {
    use crate::opencode_transport::tests::get;
    use std::sync::atomic::Ordering;
    const PAGE: &str = "session/ses_demo/message";
    let (t, backend) = setup_with_backend(Backend::default());
    backend.newest_order.store(10, Ordering::SeqCst);
    get(&t, "session").await;
    let target = t.listed("ses_demo").unwrap().0;
    t.lock()
        .change_availability(&target, agstui_projection::AvailabilityEvent::Archived);
    assert!(t.open_session("ses_demo").await);
    let head = get(&t, PAGE).await;
    let next = head["cursor"]["next"].as_str().unwrap();
    let older = get(&t, &format!("{PAGE}?cursor={next}")).await;
    assert_eq!(older["data"][1]["id"], "saved:h:item:m7");
    assert!(t.attached.borrow().is_none());
}

/// Catches a newest page answered for `Home`, and a page drawn newest first.
#[tokio::test]
async fn home_shows_the_first_page_oldest_first_and_pages_down_to_the_tail() {
    local(async {
        let mut reader = Reader::opened(200, 64, 60).await;
        assert_eq!(reader.first().await, Ok(true));
        assert_eq!(reader.shown(), (1..=60).collect::<Vec<_>>());
        assert_eq!(reader.counts().answered, 5);
        for last in [120, 180, 200] {
            let read = reader
                .data()
                .message_window(&reader.id, Window::Newer, None);
            assert!(read.await.unwrap());
            reader.data().message_sync(&reader.id).await.unwrap();
            assert!(!reader.transport.take_tail_reattached(reader.id.as_str()));
            assert_eq!(reader.shown(), (1..=last).collect::<Vec<_>>());
        }
        assert!(!reader.data().state().has_newer_messages(&reader.id));
        reader.save(201);
        assert_eq!(reader.shown().last(), Some(&201));
    })
    .await;
}

/// Catches a walk to the first page that takes the live tail off the screen of a reader who
/// moved on without a request, as `End` and scrolling do.
#[tokio::test]
async fn a_first_page_nobody_waits_for_leaves_the_live_tail_as_it_was() {
    local(async {
        let mut reader = Reader::opened(1000, 64, 60).await;
        reader.pages().hold();
        let mut read = reader
            .data()
            .message_window(&reader.id, Window::First, None);
        reader.started_reads(&mut read, 2).await;
        reader.data().message_window_cancel(&reader.id);
        reader.pages().release();
        assert!(!read.await.unwrap());
        reader.save(970);
        reader.save(1001);
        assert_eq!(reader.shown(), (941..=1001).collect::<Vec<_>>());
        assert_eq!(
            reader.transport.with_projection(|p| p.newer_trimmed()),
            Some(false)
        );
        reader.older().await.unwrap();
        assert_eq!(reader.shown(), (882..=1001).collect::<Vec<_>>());
    })
    .await;
}

/// Catches a change to a message on the first page that never reaches the screen.
#[tokio::test]
async fn the_first_page_shows_changes_to_its_messages() {
    local(async {
        let mut reader = Reader::opened(1000, 64, 60).await;
        assert_eq!(reader.first().await, Ok(true));
        for number in [1, 60, 500, 990, 1001] {
            reader.save(number);
        }
        assert_eq!(reader.shown(), (1..=60).collect::<Vec<_>>());
        let read = reader.data().message_latest(&reader.id);
        read.await.unwrap();
        assert_eq!(reader.shown(), (942..=1001).collect::<Vec<_>>());
    })
    .await;
}

/// Catches a session shorter than one page replaced by its own newest page.
#[tokio::test]
async fn home_joins_a_short_first_page_to_the_messages_already_shown() {
    local(async {
        let mut reader = Reader::opened(50, 64, 20).await;
        assert_eq!(reader.shown(), (31..=50).collect::<Vec<_>>());
        assert_eq!(reader.first().await, Ok(true));
        assert_eq!(reader.shown(), (1..=50).collect::<Vec<_>>());
    })
    .await;
}

/// Catches paging that ends where the gateway asked for a fresh cut, an old state shown for
/// a message changed before it loaded, and a live message lost while the cut was taken.
#[tokio::test]
async fn paging_goes_on_from_its_boundary_after_unloaded_messages_change() {
    for bound in [0, 2] {
        local(async {
            let mut reader = Reader::opened(100, bound, 60).await;
            for number in [3, 17, 30, 40, 90] {
                reader.save(number);
            }
            let before = reader.counts();
            reader.pages().hold();
            let read = reader
                .data()
                .message_load_more(&reader.id, Default::default());
            let mut paging = Box::pin(read);
            reader.started_reads(&mut paging, before.started + 1).await;
            reader.pages().release_next();
            // The older page is refused, and the fresh cut that follows it waits.
            reader.started_reads(&mut paging, before.started + 2).await;
            reader.save(90);
            reader.save(101);
            reader.pages().release();
            settled(&mut paging).await.unwrap();
            reader.apply_events();
            assert_eq!(reader.shown(), (1..=101).collect::<Vec<_>>());
            reader.save(102);
            reader.save(5);
            assert_eq!(reader.shown().last(), Some(&102));
        })
        .await;
    }
}

/// Catches a second refusal of the same boundary read again without end, and one that
/// leaves the session unable to page at all.
#[tokio::test]
async fn a_boundary_refused_twice_is_returned_with_its_reason_and_can_be_asked_again() {
    local(async {
        let (transport, backend) = setup_with_backend(Backend::default());
        use std::sync::atomic::Ordering::SeqCst;
        backend.newest_order.store(10, SeqCst);
        assert!(transport.refresh_sessions().await);
        assert!(transport.open_session("ses_demo").await);
        let path = "session/ses_demo/message";
        let head = send(&transport, path, None).await.bytes().await.unwrap();
        let head: Value = serde_json::from_slice(&head).unwrap();
        let older = format!("{path}?cursor={}", head["cursor"]["next"].as_str().unwrap());
        backend.expire_pin.store(true, SeqCst);
        let refused = send(&transport, &older, None).await;
        assert_eq!(refused.status, 400);
        let body: Value = serde_json::from_slice(&refused.bytes().await.unwrap()).unwrap();
        assert_eq!(
            body["message"],
            "The chat changed while loading earlier messages. Scroll up to try again."
        );
        assert_eq!(body["error"], body["message"]);
        // The head, the refused page, one fresh cut and the second refusal.
        assert_eq!(backend.page_calls.load(SeqCst), 4);
        backend.expire_pin.store(false, SeqCst);
        assert_eq!(send(&transport, &older, None).await.status, 200);
    })
    .await;
}

#[tokio::test]
async fn continuous_restarts_recover_at_the_same_boundary_in_the_store() {
    use agentstudio_gateway_contract::session_read_wire::StartAgainReason as Reason;
    for reason in [
        Reason::PinExpired,
        Reason::RangeDirty,
        Reason::AttachmentChanged,
        Reason::PositionUnknown,
    ] {
        local(async {
            let mut reader = Reader::opened(100, 64, 60).await;
            assert_eq!(reader.shown(), (41..=100).collect::<Vec<_>>());
            reader.pages().restart_next_older_read(reason);
            reader.older().await.unwrap();
            assert_eq!(reader.counts().answered, 4, "{reason:?}");
            assert_eq!(reader.shown(), (1..=100).collect::<Vec<_>>());
            assert!(!reader.data().state().has_more_messages(&reader.id));
        })
        .await;
    }
}

#[tokio::test]
async fn replacement_during_scroll_never_prepends_from_the_new_transcript() {
    use agentstudio_gateway_contract::session_read_wire::StartAgainReason as Reason;
    use serde_json::json;
    for (reason, run) in [
        (Reason::HistoryReplaced, false),
        (Reason::RunRestarted, true),
        (Reason::PinExpired, false),
        (Reason::RangeDirty, true),
    ] {
        local(async {
            let identity = |id| {
                if run {
                    json!({"kind":"inMemoryRun","routerRunId":id})
                } else {
                    json!({"kind":"savedHistory","historyId":id})
                }
            };
            let mut reader = Reader::new(100, 64, 60);
            reader.pages().replace_history(identity("h1"), 100);
            assert!(reader.transport.refresh_sessions().await);
            reader.bridge.open(reader.id.clone()).await.unwrap();
            let messages = |reader: &Reader| {
                reader.data().read(|state| {
                    state
                        .messages(&reader.id)
                        .iter()
                        .filter(|row| row.tag() != "idle")
                        .map(|row| row.id().to_owned())
                        .collect::<Vec<_>>()
                })
            };
            let prefix = if run { "run" } else { "saved" };
            let before = messages(&reader);
            assert_eq!(before.len(), 60);
            assert!(
                before
                    .iter()
                    .all(|id| id.starts_with(&format!("{prefix}:h1:")))
            );
            reader.pages().restart_next_older_read(reason);
            reader.pages().replace_history(identity("h2"), 50);
            reader.older().await.unwrap();
            assert_eq!(
                messages(&reader),
                before,
                "{reason:?} spliced a replacement"
            );
            assert!(
                reader
                    .transport
                    .take_history_replacement(reader.id.as_str())
            );
            reader.data().evict_session(&reader.id);
            reader.data().message_sync(&reader.id).await.unwrap();
            reader.apply_events();
            assert_eq!(
                messages(&reader),
                (1..=50)
                    .map(|n| format!("{prefix}:h2:group:g{n}"))
                    .collect::<Vec<_>>()
            );
            assert_eq!(
                reader.counts().answered,
                3,
                "reload should use the installed head"
            );
            assert!(
                !reader
                    .transport
                    .take_history_replacement(reader.id.as_str())
            );
        })
        .await;
    }
}

#[tokio::test]
async fn queued_head_read_cannot_follow_a_detach_to_the_same_session() {
    use crate::opencode_transport::tests::get;
    local(async {
        let reader = Reader::new(100, 64, 60);
        let t = &reader.transport;
        assert!(t.refresh_sessions().await && t.open_session("ses_demo").await);
        let path = "session/ses_demo/message";
        let head = get(t, path).await;
        let older = format!("{path}?cursor={}", head["cursor"]["next"].as_str().unwrap());
        reader.pages().hold();
        let mut first = Box::pin(send(t, &older, None));
        reader.started_reads(&mut first, 2).await;
        let mut queued = Box::pin(send(t, path, None));
        assert!(poll!(&mut queued).is_pending());
        assert_eq!(reader.counts().started, 2);
        t.detach();
        assert!(t.open_session("ses_demo").await);
        reader.pages().release();
        assert_eq!(get(t, path).await["data"], head["data"]);
        for request in [&mut first, &mut queued] {
            let response = settled(request).await;
            assert_eq!(response.status, 400);
            let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
            assert_eq!(
                body["message"],
                "The chat changed. Open it again to read these messages."
            );
        }
        assert_eq!(reader.counts().started, 3);
        assert_eq!(reader.counts().cancelled, 1);
    })
    .await;
}

#[tokio::test]
async fn queued_scroll_during_replacement_ends_without_a_stale_cursor_error() {
    concurrent_scrolls(true).await;
}

#[tokio::test]
async fn simultaneous_scrolls_share_the_published_boundary() {
    concurrent_scrolls(false).await;
}

async fn concurrent_scrolls(replaced: bool) {
    use crate::opencode_transport::tests::get;
    use agentstudio_gateway_contract::session_read_wire::StartAgainReason;
    local(async {
        let reader = Reader::new(100, 64, 60);
        let t = &reader.transport;
        assert!(t.refresh_sessions().await && t.open_session("ses_demo").await);
        let path = "session/ses_demo/message";
        let head = get(t, path).await;
        let older = format!("{path}?cursor={}", head["cursor"]["next"].as_str().unwrap());
        reader.pages().hold();
        let mut first = Box::pin(get(t, &older));
        reader.started_reads(&mut first, 2).await;
        let mut second = Box::pin(get(t, &older));
        assert!(poll!(&mut second).is_pending());
        assert_eq!(reader.counts().started, 2);
        if replaced {
            reader
                .pages()
                .restart_next_older_read(StartAgainReason::HistoryReplaced);
            reader.pages().replace_history(
                serde_json::json!({"kind":"savedHistory","historyId":"h2"}),
                50,
            );
        }
        reader.pages().release();
        let page = settled(&mut first).await;
        if replaced {
            assert_eq!(page["data"], serde_json::json!([]));
        } else {
            assert_eq!(page["data"][0]["id"], "saved:h:group:g40");
        }
        assert!(page["cursor"]["next"].is_null());
        assert_eq!(settled(&mut second).await, page);
        assert_eq!(reader.counts().answered, if replaced { 3 } else { 2 });
    })
    .await;
}

/// Catches a read that goes on at the gateway after its session left the screen.
#[tokio::test]
async fn leaving_the_session_cancels_the_page_on_its_way() {
    local(async {
        let mut reader = Reader::opened(200, 64, 60).await;
        for home in [false, true] {
            let before = reader.counts();
            reader.pages().hold();
            let read = if home {
                let read = reader
                    .data()
                    .message_window(&reader.id, Window::First, None);
                Box::pin(async move { read.await.map(|_| ()) })
                    as futures_util::future::LocalBoxFuture<'_, _>
            } else {
                Box::pin(
                    reader
                        .data()
                        .message_load_more(&reader.id, Default::default()),
                )
            };
            let mut read = read;
            reader.started_reads(&mut read, before.started + 1).await;
            assert!(reader.transport.open_session("ses_1").await);
            assert!(settled(&mut read).await.is_err());
            assert_eq!(reader.counts().cancelled, before.cancelled + 1);
            assert_eq!(reader.counts().answered, before.answered);
            reader.pages().release();
            reader.bridge.open(reader.id.clone()).await.unwrap();
            assert_eq!(reader.shown(), (141..=200).collect::<Vec<_>>());
        }
    })
    .await;
}

#[tokio::test]
async fn tail_reattachment_belongs_to_one_search_window_and_one_focus() {
    local(async {
        let mut reader = Reader::opened(520, 64, 60).await;
        let source = reader.transport.clone();
        let target = source.lock().focused.clone().unwrap();
        let id = reader.id.clone();
        let take = || source.take_tail_reattached(id.as_str());
        assert!(!take());
        reader.older().await.unwrap();
        assert!(!take());
        reader.data().message_invalidate(&id);
        reader.data().message_sync(&id).await.unwrap();
        assert!(!take());
        for attempt in 0..4 {
            crate::SearchJump::Around(reader.pages().hit(120))
                .open(&source, &target)
                .await
                .unwrap();
            let window = source.search_window_for_item(&target, "m120").unwrap();
            assert!(
                reader
                    .data()
                    .message_window(&id, window, None)
                    .await
                    .unwrap()
            );
            assert!(reader.data().state().has_newer_messages(&id));
            assert!(!take());
            reader.data().message_latest(&id).await.unwrap();
            assert!(!reader.data().state().has_newer_messages(&id));
            assert!(!source.take_tail_reattached("ses_other"));
            if attempt == 0 || attempt == 2 {
                assert!(take());
                assert!(!take());
            }
        }
        source.detach();
        assert!(!take());
    })
    .await;
}
