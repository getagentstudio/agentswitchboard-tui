//! Calls through public ports. No sockets or system time.
mod central_upgrade;
mod link_recovery;
mod service_calls;
use agentstudio_link_core::{LinkClock, LinkInstant, LinkSleep};
use tokio::sync::watch;
struct Clock(watch::Sender<u64>);
impl Default for Clock {
    fn default() -> Self {
        Self(watch::channel(0).0)
    }
}
impl LinkClock for Clock {
    fn now(&self) -> LinkInstant {
        LinkInstant::from_millis(*self.0.borrow())
    }
    fn now_unix_ms(&self) -> u64 {
        1000 + *self.0.borrow()
    }
    fn sleep_until(&self, at: LinkInstant) -> LinkSleep {
        let mut rx = self.0.subscribe();
        Box::pin(async move {
            let _ready = rx.wait_for(|n| *n >= at.as_millis()).await;
        })
    }
}
