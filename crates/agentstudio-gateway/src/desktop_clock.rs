#![expect(clippy::disallowed_methods, reason = "T-0368")]
use agentstudio_gateway_core::ports::{
    id_issuer::CorrelationIdIssuer,
    task_spawner::{SpawnedTask, TaskSpawner},
};
use agentstudio_link_core::{LinkClock, LinkInstant, LinkSleep};
use hyper::rt::{Sleep, Timer};
use std::{
    pin::Pin,
    sync::{Arc, Mutex, OnceLock},
    task::{Context, Poll},
    time::{Duration, Instant},
};
pub fn process_clock() -> Arc<dyn LinkClock> {
    static CLOCK: OnceLock<Arc<dyn LinkClock>> = OnceLock::new();
    CLOCK
        .get_or_init(|| Arc::new(agentstudio_link_quiche::SystemLinkClock::starting_now()))
        .clone()
}
#[derive(Clone)]
pub(crate) struct ClockHyperTimer {
    clock: Arc<dyn LinkClock>,
    origin: Instant,
    start: LinkInstant,
}
impl ClockHyperTimer {
    pub(crate) fn new(clock: Arc<dyn LinkClock>) -> Self {
        Self {
            origin: Instant::now(),
            start: clock.now(),
            clock,
        }
    }
}
// Hyper requires Sync even though polling needs exclusive access.
struct ClockSleep(Mutex<LinkSleep>);
impl Future for ClockSleep {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        self.0
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_mut()
            .poll(cx)
    }
}
impl Sleep for ClockSleep {}
impl Timer for ClockHyperTimer {
    fn now(&self) -> Instant {
        self.origin
            + Duration::from_millis(
                self.clock
                    .now()
                    .as_millis()
                    .saturating_sub(self.start.as_millis()),
            )
    }
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Sleep>> {
        Box::pin(ClockSleep(Mutex::new(
            self.clock.sleep_until(self.clock.now().after(duration)),
        )))
    }
    fn sleep_until(&self, deadline: Instant) -> Pin<Box<dyn Sleep>> {
        let at = self
            .start
            .after(deadline.saturating_duration_since(self.origin));
        Box::pin(ClockSleep(Mutex::new(self.clock.sleep_until(at))))
    }
}
#[derive(Default)]
pub struct TokioTaskSpawner;
impl TaskSpawner for TokioTaskSpawner {
    fn spawn(&self, task: futures_util::future::BoxFuture<'static, ()>) -> SpawnedTask {
        let handle = tokio::spawn(task);
        SpawnedTask::new(move || handle.abort())
    }
}
pub struct UuidV7CorrelationIssuer;
impl CorrelationIdIssuer for UuidV7CorrelationIssuer {
    fn next_correlation_id(&self, millis: u64) -> central_link_protocol::CorrelationId {
        let nanos = u32::try_from(millis % 1000).unwrap_or_default() * 1_000_000;
        central_link_protocol::CorrelationId::mint(uuid::Timestamp::from_unix(
            uuid::NoContext,
            millis / 1000,
            nanos,
        ))
    }
}
