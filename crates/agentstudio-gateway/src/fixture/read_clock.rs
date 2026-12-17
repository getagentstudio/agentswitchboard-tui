//! The one clock a scripted source holds reads against (AGENTS.md "Time"). The gateway binary
//! creates the process clock once at launch and passes it down; tests create a manual clock,
//! learn causally when reads are held on it, and advance it themselves.

use std::{
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::{Duration, Instant},
};

use hyper::rt::{Sleep, Timer};
use hyper_util::rt::TokioTimer;
use tokio::sync::watch;

#[derive(Clone, Debug)]
pub enum ReadClock {
    /// The process's own timer, created once by the gateway binary.
    Process,
    /// A clock only its owner advances.
    Manual(ManualClock),
}

#[derive(Clone)]
pub(crate) struct ReadClockTimer(pub(crate) ReadClock);

struct ClockSleep(Pin<Box<dyn Future<Output = ()> + Send + Sync>>);

impl Future for ClockSleep {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        self.0.as_mut().poll(cx)
    }
}

impl Sleep for ClockSleep {}

impl Timer for ReadClockTimer {
    fn now(&self) -> Instant {
        match &self.0 {
            ReadClock::Process => TokioTimer::new().now(),
            ReadClock::Manual(clock) => clock.origin + clock.state.borrow().now,
        }
    }

    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Sleep>> {
        let clock = self.0.clone();
        Box::pin(ClockSleep(Box::pin(
            async move { clock.sleep(duration).await },
        )))
    }

    fn sleep_until(&self, deadline: Instant) -> Pin<Box<dyn Sleep>> {
        match &self.0 {
            ReadClock::Process => TokioTimer::new().sleep_until(deadline),
            ReadClock::Manual(clock) => {
                let at = deadline.saturating_duration_since(clock.origin);
                let clock = clock.clone();
                Box::pin(ClockSleep(Box::pin(
                    async move { clock.sleep_until(at).await },
                )))
            }
        }
    }
}

impl ReadClock {
    pub(crate) fn deadline(
        &self,
        duration: Duration,
    ) -> Option<agentstudio_link_quiche::LinkSleep> {
        Some(match self {
            Self::Process => {
                let at = tokio::time::Instant::now().checked_add(duration)?;
                Box::pin(tokio::time::sleep_until(at))
            }
            Self::Manual(clock) => {
                let at = clock.state.borrow().now.checked_add(duration)?;
                let mut changes = clock.state.subscribe();
                Box::pin(async move {
                    let _ = changes.wait_for(|state| state.now >= at).await;
                })
            }
        })
    }

    /// Wait until `duration` has passed on this clock.
    pub async fn sleep(&self, duration: Duration) {
        match self {
            Self::Process => tokio::time::sleep(duration).await,
            Self::Manual(clock) => clock.sleep(duration).await,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct ManualState {
    now: Duration,
    /// Sleeps waiting on this clock: a read held by the source.
    sleepers: usize,
}

/// A clock that moves only when advanced; its sleepers are visible, so a test learns that a
/// read is held from the read itself, not from elapsed time.
#[derive(Clone, Debug)]
pub struct ManualClock {
    // Hyper expresses deadlines as Instants. Only advance() moves time from this origin.
    origin: Instant,
    state: Arc<watch::Sender<ManualState>>,
}

impl Default for ManualClock {
    fn default() -> Self {
        Self {
            origin: ReadClockTimer(ReadClock::Process).now(),
            state: Arc::new(watch::channel(ManualState::default()).0),
        }
    }
}

impl ManualClock {
    pub fn advance(&self, by: Duration) {
        self.state.send_modify(|state| state.now += by);
    }

    /// Wait until exactly `count` sleeps are waiting on this clock.
    pub async fn until_sleeping(&self, count: usize) {
        let mut changes = self.state.subscribe();
        let _reached = changes.wait_for(|state| state.sleepers == count).await;
    }

    async fn sleep(&self, duration: Duration) {
        let deadline = self.state.borrow().now + duration;
        self.sleep_until(deadline).await;
    }

    async fn sleep_until(&self, deadline: Duration) {
        let _sleeping = Sleeping::start(&self.state);
        let mut changes = self.state.subscribe();
        let _passed = changes.wait_for(|state| state.now >= deadline).await;
    }
}

/// One sleep counted while it waits, uncounted when it ends or is dropped (a cancelled read).
struct Sleeping<'clock>(&'clock watch::Sender<ManualState>);

impl<'clock> Sleeping<'clock> {
    fn start(state: &'clock watch::Sender<ManualState>) -> Self {
        state.send_modify(|state| state.sleepers += 1);
        Self(state)
    }
}

impl Drop for Sleeping<'_> {
    fn drop(&mut self) {
        self.0
            .send_modify(|state| state.sleepers = state.sleepers.saturating_sub(1));
    }
}
