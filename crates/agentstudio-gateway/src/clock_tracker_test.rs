//! Manual LinkClock with a causal signal for held reads and Hyper deadlines.
use agentstudio_link_core::{LinkClock, LinkInstant, LinkSleep};
use agentstudio_link_quiche::ManualLinkClock;
use tokio::sync::watch;
#[derive(Clone)]
pub(crate) struct TrackedClock {
    inner: ManualLinkClock,
    waiting: watch::Sender<usize>,
}
impl Default for TrackedClock {
    fn default() -> Self {
        Self {
            inner: ManualLinkClock::at_unix_ms(0),
            waiting: watch::channel(0).0,
        }
    }
}
impl TrackedClock {
    pub fn advance(&self, by: std::time::Duration) {
        self.inner.advance(by)
    }
    pub async fn until_sleeping(&self, count: usize) {
        let mut rx = self.waiting.subscribe();
        let _held = rx.wait_for(|n| *n == count).await;
    }
}
struct Waiting(watch::Sender<usize>);
impl Drop for Waiting {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n -= 1)
    }
}
impl LinkClock for TrackedClock {
    fn now(&self) -> LinkInstant {
        self.inner.now()
    }
    fn now_unix_ms(&self) -> u64 {
        self.inner.now_unix_ms()
    }
    fn sleep_until(&self, at: LinkInstant) -> LinkSleep {
        let waiting = self.waiting.clone();
        let pending = self.inner.sleep_until(at);
        Box::pin(async move {
            waiting.send_modify(|n| *n += 1);
            let _guard = Waiting(waiting);
            pending.await
        })
    }
}
