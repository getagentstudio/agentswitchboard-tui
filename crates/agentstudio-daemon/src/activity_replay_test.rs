use super::*;
use agentstudio_test_support::ManualLinkClock;
use std::time::Duration;
use tokio::sync::oneshot;
struct Harness {
    bridge: RouterReadBridge,
    requests: mpsc::UnboundedReceiver<oneshot::Sender<bool>>,
    seen: mpsc::UnboundedReceiver<(Method, String)>,
    position: Arc<AtomicU64>,
    clock: Arc<ManualLinkClock>,
    serial: u64,
}
impl Harness {
    async fn new() -> Self {
        let (start, requests) = mpsc::unbounded_channel();
        let position = Arc::new(AtomicU64::new(5));
        let (client, seen) = page_router_with_replays(Some(ReplayControl {
            position: position.clone(),
            requests: start,
        }))
        .await;
        let mut bridge = bridge();
        let clock = Arc::new(ManualLinkClock::new());
        bridge.client = client;
        bridge.machine_id = pin_id(20);
        bridge.clock = clock.clone();
        Self {
            bridge,
            requests,
            seen,
            position,
            clock,
            serial: 0,
        }
    }
    async fn ask(&mut self, id: &str) -> ReadKey {
        self.serial += 1;
        let read = ReadKey {
            link: LinkSerial(7),
            request: RequestId(self.serial),
        };
        let ticket = WorkspaceTicketBytes::new(b"swt1.ticket-token".to_vec()).unwrap();
        assert!(
            self.bridge
                .start_activity(read, session(id), Some(&ticket))
                .raw_bytes_follow
        );
        self.expect(Method::POST, read).await;
        read
    }
    async fn expect(&mut self, method: Method, read: ReadKey) {
        let reader = format!("agentstudio-daemon-link-7-p-{}", read.request.0);
        assert_eq!(next_seen(&mut self.seen).await, (method, reader));
    }
    async fn page_only(&mut self, id: &str) {
        let read = self.ask(id).await;
        self.expect(Method::DELETE, read).await;
    }
    async fn replay(&mut self, id: &str) -> (ReadKey, oneshot::Sender<bool>) {
        let read = self.ask(id).await;
        self.expect(Method::POST, read).await;
        (read, self.requests.recv().await.unwrap())
    }
    fn waiting(&self, id: &str) -> Option<u64> {
        lock(&self.bridge.activity[&(LinkSerial(7), session(id))])
            .as_ref()?
            .answer()?
            .get("waiting")?
            .as_u64()
    }
}
#[tokio::test]
async fn activity_question_cancellation_preserves_twenty_second_replay_and_its_pin() {
    let mut h = Harness::new().await;
    h.page_only("a").await;
    let (first, answer) = h.replay("a").await;
    h.bridge.cancel_read_on(first);
    h.clock.advance(Duration::from_secs(20));
    h.page_only("a").await;
    assert_eq!(h.waiting("a"), None);
    answer.send(true).unwrap();
    h.expect(Method::DELETE, first).await;
    h.page_only("a").await;
    assert_eq!(h.waiting("a"), Some(1));
    assert_eq!(h.bridge.replay_slots.available_permits(), 2);
}
#[tokio::test]
async fn activity_retry_counts_only_later_questions_and_caps_at_eight() {
    let mut h = Harness::new().await;
    h.page_only("a").await;
    for delay in [2, 4, 8, 8] {
        let (read, answer) = h.replay("a").await;
        answer.send(false).unwrap();
        h.expect(Method::DELETE, read).await;
        for _ in 1..delay {
            h.page_only("a").await;
        }
        assert_eq!(h.waiting("a"), None);
    }
    let (read, answer) = h.replay("a").await;
    answer.send(true).unwrap();
    h.expect(Method::DELETE, read).await;
    h.page_only("a").await;
    assert_eq!(h.waiting("a"), Some(1));
}
#[tokio::test]
async fn activity_two_slots_timeout_and_link_loss_release_each_reader() {
    let mut h = Harness::new().await;
    for chat in ["a", "b", "c"] {
        h.page_only(chat).await;
    }
    let (a, _hold_a) = h.replay("a").await;
    h.clock.advance(Duration::from_secs(1));
    let (b, _hold_b) = h.replay("b").await;
    h.page_only("c").await;
    assert_eq!(h.bridge.replay_slots.available_permits(), 0);
    h.clock.advance(Duration::from_secs(59));
    h.expect(Method::DELETE, a).await;
    let (c, _hold_c) = h.replay("c").await;
    h.bridge.connection_closed_on(b.link);
    let mut closed = [next_seen(&mut h.seen).await, next_seen(&mut h.seen).await];
    closed.sort_by_key(|(_, id)| id.clone());
    assert_eq!(
        closed,
        [b, c].map(|r| (
            Method::DELETE,
            format!("agentstudio-daemon-link-7-p-{}", r.request.0)
        ))
    );
    assert!(h.bridge.activity.is_empty());
    assert_eq!(h.bridge.replay_slots.available_permits(), 2);
}
#[tokio::test]
async fn activity_movement_and_turn_end_retire_the_old_replay() {
    for position in [6, 0] {
        let mut h = Harness::new().await;
        h.page_only("a").await;
        let (old, _hold) = h.replay("a").await;
        h.position.store(position, Ordering::SeqCst);
        let current = h.ask("a").await;
        let mut closed = [next_seen(&mut h.seen).await, next_seen(&mut h.seen).await];
        closed.sort_by_key(|(_, id)| id.clone());
        assert_eq!(
            closed,
            [old, current].map(|r| (
                Method::DELETE,
                format!("agentstudio-daemon-link-7-p-{}", r.request.0)
            ))
        );
        assert_eq!(h.waiting("a"), None);
        assert_eq!(h.bridge.replay_slots.available_permits(), 2);
    }
}
