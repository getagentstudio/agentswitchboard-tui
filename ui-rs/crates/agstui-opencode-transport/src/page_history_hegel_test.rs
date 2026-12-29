//! Any order of paging, changes, cancels, leaving and returning leaves one unbroken run of
//! messages in the store, each in its newest state, and no read running at the gateway.
use super::{Reader, local, settled};
use crate::{SearchJump, opencode_transport::tests::send};
use agentstudio_test_support::{ReachTracker, campaign_settings};
use futures_util::{FutureExt, future::LocalBoxFuture, poll};
use hegel::{TestCase, generators as gen_case};
use opencode_store::Window;

const REACH: &[&str] = &[
    "older page",
    "first page",
    "newer page",
    "newest page again",
    "hit opened",
    "changed while loaded",
    "changed while unloaded",
    "new message",
    "pin expired",
    "fresh cut while paging",
    "changed during a read",
    "changed between two reads",
    "left during a read",
    "dropped during a read",
    "moved on during a read",
    "moved on without a word",
    "returned",
    "first message reached by paging",
];

fn number(case: &TestCase, most: u64) -> u64 {
    case.draw(gen_case::integers::<u64>().min_value(1).max_value(most))
}

impl Reader {
    fn has_older(&self) -> bool {
        self.data().state().has_more_messages(&self.id)
    }

    /// One page up. A request reads a bounded number of pages to find its boundary again,
    /// so a deep reader may have to ask more than once.
    async fn page_up(&mut self, reach: &mut ReachTracker) {
        let oldest = self.shown().first().copied();
        let before = self.counts();
        for _ in 0..40 {
            if self.older().await.is_ok() {
                assert!(self.shown().first().copied() < oldest, "no older page came");
                if self.counts().started > before.started + 1 {
                    reach.mark("fresh cut while paging");
                }
                return reach.mark("older page");
            }
        }
        panic!("paging up never got past {oldest:?}");
    }

    /// OpenCode can read the tail again on its own after a move. Once nothing holds reads up,
    /// each one ends.
    async fn reads_end(&mut self) {
        for _ in 0..1000 {
            let counts = self.counts();
            if counts.started == counts.answered + counts.cancelled {
                return self.apply_events();
            }
            tokio::task::yield_now().await;
        }
        panic!("a read is still running: {:?}", self.counts());
    }

    async fn come_back(&mut self) {
        self.bridge.open(self.id.clone()).await.unwrap();
        self.apply_events();
    }

    /// Starts a page up or `Home`, and ends it one way or another before it is answered.
    async fn interrupt_a_read(&mut self, case: &TestCase, reach: &mut ReachTracker) {
        let before = self.counts();
        self.pages().hold();
        let ending = case.draw(gen_case::integers::<u8>().max_value(3));
        let from_store = ending != 1;
        let loading_older = from_store && self.has_older() && case.draw(gen_case::booleans());
        let mut read: LocalBoxFuture<'static, Result<bool, opencode_store::Error>> = if !from_store
        {
            let transport = self.transport.clone();
            Box::pin(async move {
                let path = "session/ses_demo/message?limit=60&order=asc";
                Ok(send(&transport, path, None).await.status == 200)
            })
        } else if loading_older {
            let read = self.data().message_load_more(&self.id, Default::default());
            Box::pin(read.map(|result| result.map(|()| true)))
        } else {
            let read = self.data().message_window(&self.id, Window::First, None);
            Box::pin(read.map(|result| result.map(|_| true)))
        };
        for _ in 0..100 {
            if poll!(&mut read).is_ready() {
                // The loaded messages held the answer.
                return self.pages().release();
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(self.counts().started, before.started + 1);
        for _ in 0..number(case, 4) - 1 {
            let newest = self.pages().newest();
            self.save(number(case, newest + 1));
            reach.mark("changed during a read");
        }
        match ending {
            0 => {
                assert!(self.transport.open_session("ses_1").await);
                assert!(settled(&mut read).await.is_err());
                assert_eq!(self.counts().cancelled, before.cancelled + 1);
                assert_eq!(self.counts().answered, before.answered);
                self.pages().release();
                self.come_back().await;
                reach.mark("left during a read");
            }
            1 => {
                drop(read);
                assert_eq!(self.counts().cancelled, before.cancelled + 1);
                self.pages().release();
                reach.mark("dropped during a read");
                // The store never asked for that page, so it reads the tail again itself.
                self.come_back().await;
            }
            2 => {
                let hit = self.pages().hit(self.pages().newest());
                let target = self.transport.listed("ses_demo").unwrap().0;
                let mut opened =
                    Box::pin(SearchJump::NewestThroughHit(hit).open(&self.transport, &target));
                assert!(poll!(&mut opened).is_pending());
                assert!(settled(&mut read).await.is_err());
                assert_eq!(self.counts().cancelled, before.cancelled + 1);
                self.pages().release();
                opened.await.unwrap();
                self.data().evict_session(&self.id);
                self.data().message_sync(&self.id).await.unwrap();
                self.apply_events();
                reach.mark("moved on during a read");
            }
            _ => {
                self.pages().release_next();
                for _ in 0..100 {
                    if poll!(&mut read).is_ready() {
                        self.apply_events();
                        return self.pages().release();
                    }
                    tokio::task::yield_now().await;
                }
                // Another read follows the first: a fresh cut, or the next page of a walk.
                let newest = self.pages().newest();
                self.save(number(case, newest));
                self.save(newest + 1);
                reach.mark("changed between two reads");
                self.pages().release();
                match settled(&mut read).await {
                    Err(error) if loading_older => {
                        // One fresh cut and eight older requests exhaust this call.
                        // The next Page Up must still advance from the same boundary.
                        assert!(
                            matches!(
                                &*error,
                                adapter_api::error::Error::UnexpectedStatus { status: 409 }
                            ),
                            "{error:?}"
                        );
                        assert_eq!(self.counts().started - before.started, 9);
                        self.page_up(reach).await;
                    }
                    result => assert!(result.unwrap()),
                }
                self.apply_events();
            }
        }
    }
}

async fn history(case: TestCase, reach: &mut ReachTracker) {
    let newest = number(&case, 500);
    let bound = case.draw(gen_case::integers::<usize>().max_value(4));
    let page = u32::try_from(number(&case, 100)).unwrap();
    let mut reader = Reader::opened(newest, bound, page).await;
    for _ in 0..number(&case, 24) {
        let newest = reader.pages().newest();
        match case.draw(gen_case::integers::<u8>().max_value(10)) {
            0 | 1 if reader.has_older() => reader.page_up(reach).await,
            0..=2 => {
                let changed = number(&case, newest);
                let loaded = reader.shown().contains(&changed);
                reader.save(changed);
                reach.mark(if loaded {
                    "changed while loaded"
                } else {
                    "changed while unloaded"
                });
            }
            3 => {
                reader.save(newest + 1);
                reach.mark("new message");
            }
            4 => {
                reader.pages().expire_pin();
                reach.mark("pin expired");
            }
            5 => {
                assert_eq!(reader.first().await, Ok(true));
                assert_eq!(reader.shown().first(), Some(&1));
                reach.mark("first page");
            }
            10 if reader.data().state().has_newer_messages(&reader.id) => {
                let last = reader.shown().last().copied();
                let read = reader
                    .data()
                    .message_window(&reader.id, Window::Newer, None);
                assert!(read.await.unwrap());
                reader.reads_end().await;
                reader.data().message_sync(&reader.id).await.unwrap();
                reader.apply_events();
                assert!(reader.shown().last().copied() >= last);
                reach.mark("newer page");
            }
            6 if case.draw(gen_case::booleans()) => {
                // `End` before the first page came: the store stays at the tail, or goes
                // back to it, and tells nobody.
                reader.pages().hold();
                let mut read = reader
                    .data()
                    .message_window(&reader.id, Window::First, None);
                let mut waiting = true;
                for _ in 0..100 {
                    waiting = waiting && poll!(&mut read).is_pending();
                    tokio::task::yield_now().await;
                }
                if waiting {
                    reader.data().message_window_cancel(&reader.id);
                    reader.pages().release();
                    assert!(!settled(&mut read).await.unwrap());
                    reach.mark("moved on without a word");
                }
                reader.pages().release();
            }
            6 => {
                reader.data().message_latest(&reader.id).await.unwrap();
                reader.apply_events();
                // A window a deep hit cut short of the tail offers the way back instead.
                let trimmed = reader.transport.with_projection(|p| p.newer_trimmed());
                if trimmed == Some(false) {
                    assert_eq!(reader.shown().last(), Some(&newest));
                    reach.mark("newest page again");
                }
            }
            7 => {
                let target = number(&case, newest);
                let jump = SearchJump::NewestThroughHit(reader.pages().hit(target));
                reader.bridge.jump(jump).await.unwrap();
                reader.apply_events();
                assert_eq!(
                    reader.shown(),
                    (target..=newest.min(target + 399)).collect::<Vec<_>>()
                );
                reach.mark("hit opened");
            }
            8 => {
                assert!(reader.transport.open_session("ses_1").await);
                reader.save(number(&case, newest + 1));
                reader.come_back().await;
                assert_eq!(reader.shown().last(), Some(&reader.pages().newest()));
                reach.mark("returned");
            }
            _ => reader.interrupt_a_read(&case, reach).await,
        }
        reader.reads_end().await;
        reader.shown();
    }
    let paged = reader.has_older();
    while reader.has_older() {
        reader.page_up(reach).await;
    }
    assert_eq!(reader.shown().first(), Some(&1));
    if paged {
        reach.mark("first message reached by paging");
    }
}

/// A hit past the message limit leaves the transcript as it was, live messages included.
async fn refused_hit(case: TestCase, reach: &mut ReachTracker) {
    let depth = 600 + number(&case, 50);
    let newest = depth - 1 + number(&case, 50);
    let mut reader = Reader::opened(newest, 64, 60).await;
    let shown = reader.shown();
    let target = reader.transport.listed("ses_demo").unwrap().0;
    let hit = reader.pages().hit(newest + 1 - depth);
    reader.pages().hold();
    let transport = reader.transport.clone();
    let mut opened = Box::pin(SearchJump::NewestThroughHit(hit).open(&transport, &target));
    assert!(poll!(&mut opened).is_pending());
    let arrived = number(&case, 4) - 1;
    for _ in 0..arrived {
        reader.save(reader.pages().newest() + 1);
    }
    reader.pages().release();
    assert_eq!(
        opened.await,
        Err(crate::JumpRefusal::TooDeep { limit: 600 })
    );
    reader.apply_events();
    let expected: Vec<_> = (shown[0]..=newest + arrived).collect();
    assert_eq!(reader.shown(), expected);
    reader.save(newest + arrived + 1);
    assert_eq!(reader.shown().last(), Some(&(newest + arrived + 1)));
    reach.mark(if arrived > 0 {
        "messages arrived meanwhile"
    } else {
        "nothing arrived"
    });
}

#[tokio::test]
async fn paging_forward_keeps_edits_to_the_visible_prefix() {
    local(async {
        let mut reader = Reader::opened(400, 0, 67).await;
        for _ in 0..5 {
            reader.older().await.unwrap();
        }
        assert!(
            reader
                .data()
                .message_window(&reader.id, Window::Newer, None)
                .await
                .unwrap()
        );
        reader.reads_end().await;
        reader.data().message_sync(&reader.id).await.unwrap();
        reader.apply_events();
        reader.reads_end().await;
        let visible = reader.shown();
        assert_eq!(visible.first(), Some(&1));
        reader.save(1);
        assert_eq!(reader.shown(), visible);
    })
    .await;
}

#[tokio::test]
async fn an_older_page_still_on_screen_receives_edits_after_the_tail_moves() {
    local(async {
        let mut reader = Reader::opened(400, 0, 67).await;
        for _ in 0..5 {
            reader.older().await.unwrap();
        }
        // The store drops the newest whole page to protect the older viewport.
        let visible = (1..=333).collect::<Vec<_>>();
        assert_eq!(reader.shown(), visible);
        reader.save(401);
        assert_eq!(reader.shown(), visible);
        reader.save(1);
        assert_eq!(reader.shown(), visible);
    })
    .await;
}

#[tokio::test]
async fn a_short_home_page_keeps_receiving_edits_after_paging_to_the_start() {
    local(async {
        let mut reader = Reader::opened(59, 0, 30).await;
        reader.older().await.unwrap();
        assert_eq!(reader.first().await, Ok(true));
        reader.reads_end().await;
        assert_eq!(reader.shown().first(), Some(&1));
        reader.save(1);
        assert_eq!(reader.shown().first(), Some(&1));
    })
    .await;
}

#[tokio::test]
async fn a_search_hit_still_on_screen_receives_edits_after_the_tail_moves() {
    local(async {
        let mut reader = Reader::opened(400, 0, 1).await;
        let hit = reader.pages().hit(1);
        reader
            .bridge
            .jump(SearchJump::NewestThroughHit(hit))
            .await
            .unwrap();
        reader.apply_events();
        assert_eq!(reader.shown().first(), Some(&1));
        reader.save(401);
        assert_eq!(reader.shown().last(), Some(&401));
        reader.save(1);
        assert_eq!(reader.shown().first(), Some(&1));
    })
    .await;
}

fn campaign(
    name: &str,
    cases: u64,
    reach: &mut ReachTracker,
    run: impl AsyncFn(TestCase, &mut ReachTracker),
) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    hegel::Hegel::new(|case| runtime.block_on(local(run(case, reach))))
        .settings(campaign_settings(name, cases))
        .run();
}

#[test]
fn any_order_of_moves_and_changes_shows_an_unbroken_newest_transcript() {
    let mut reach = ReachTracker::new(REACH);
    campaign("page history", 200, &mut reach, history);
    eprintln!("{reach:?}");
    reach.assert_all_reached();
}

#[test]
fn a_hit_past_the_limit_leaves_the_transcript_and_its_live_tail() {
    let mut reach = ReachTracker::new(&["messages arrived meanwhile", "nothing arrived"]);
    campaign("refused hit", 40, &mut reach, refused_hit);
    eprintln!("{reach:?}");
    reach.assert_all_reached();
}
