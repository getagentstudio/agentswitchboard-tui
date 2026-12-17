//! The one clock the link reads and waits on, injected into both sides and
//! into the transport binding.
//!
//! It gives two readings from one source: a monotonic instant the machines
//! time their deadlines on, and UTC milliseconds that Central's records and
//! tickets are dated in (`not_after`, ticket expiry). `TokioLinkClock` reads
//! Tokio's clock, which a paused or simulated runtime (Turmoil in V6)
//! controls, with UTC counted from an origin its creator passes in.
//! `ManualLinkClock` moves only when told to. Nothing in the link reads the
//! wall clock or sleeps on Tokio's time except through one of them.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use agentstudio_link_core::LinkInstant;
use tokio::sync::watch;
use tokio::time::Instant;

/// A wait on the link's clock, ready once the clock reaches its instant.
pub type LinkSleep = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

pub trait LinkClock: Send + Sync + 'static {
    fn now(&self) -> LinkInstant;
    /// UTC now, in milliseconds since the Unix epoch, on the same clock.
    fn now_unix_ms(&self) -> u64;
    /// A wait that ends once this clock reaches `at`: the only way the link
    /// waits on time (keepalives, idle turns, machine deadlines).
    fn sleep_until(&self, at: LinkInstant) -> LinkSleep;
}

/// The monotonic instant at which UTC reaches `unix_ms`, on `clock`; now if
/// it already has.
pub fn instant_at_unix_ms(clock: &dyn LinkClock, unix_ms: u64) -> LinkInstant {
    let remaining = unix_ms.saturating_sub(clock.now_unix_ms());
    clock.now().after(Duration::from_millis(remaining))
}

/// The UTC origin for a clock whose UTC reading nothing reads: tests of the
/// M3 direct link (no introduction).
pub const UNREAD_UNIX_ORIGIN_MS: u64 = 0;

/// Milliseconds since the clock was made, on Tokio's clock.
#[derive(Clone, Copy, Debug)]
pub struct TokioLinkClock {
    origin: Instant,
    unix_origin_ms: u64,
}

impl TokioLinkClock {
    /// A clock starting now, whose UTC reading starts at `unix_origin_ms`:
    /// the caller that creates the one clock says what UTC time it is.
    pub fn starting_now(unix_origin_ms: u64) -> Self {
        Self {
            origin: Instant::now(),
            unix_origin_ms,
        }
    }

    fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.origin.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}

impl LinkClock for TokioLinkClock {
    fn now(&self) -> LinkInstant {
        LinkInstant::from_millis(self.elapsed_ms())
    }

    fn now_unix_ms(&self) -> u64 {
        self.unix_origin_ms.saturating_add(self.elapsed_ms())
    }

    fn sleep_until(&self, at: LinkInstant) -> LinkSleep {
        Box::pin(tokio::time::sleep_until(
            self.origin + Duration::from_millis(at.as_millis()),
        ))
    }
}

/// The production clock: Tokio's monotonic clock, with UTC read from the
/// system clock once, when the process makes its one clock, and counted
/// forward on the monotonic clock after that, so UTC never steps under the
/// link's deadlines.
#[derive(Clone, Copy, Debug)]
pub struct SystemLinkClock {
    clock: TokioLinkClock,
}

impl SystemLinkClock {
    pub fn starting_now() -> Self {
        let unix_origin_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| {
                u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
            });
        Self {
            clock: TokioLinkClock::starting_now(unix_origin_ms),
        }
    }
}

impl LinkClock for SystemLinkClock {
    fn now(&self) -> LinkInstant {
        self.clock.now()
    }

    fn now_unix_ms(&self) -> u64 {
        self.clock.now_unix_ms()
    }

    fn sleep_until(&self, at: LinkInstant) -> LinkSleep {
        self.clock.sleep_until(at)
    }
}

/// Both readings of a manual clock, in milliseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ManualReading {
    monotonic_ms: u64,
    unix_ms: u64,
}

/// A clock that stands still until `advance` moves it; every wait on it
/// ends when an advance reaches its instant. Tests drive expiry with it and
/// never wait on real time.
#[derive(Clone, Debug)]
pub struct ManualLinkClock {
    reading: Arc<watch::Sender<ManualReading>>,
}

impl ManualLinkClock {
    /// A clock at monotonic zero and UTC `unix_ms`.
    pub fn at_unix_ms(unix_ms: u64) -> Self {
        let (reading, _) = watch::channel(ManualReading {
            monotonic_ms: 0,
            unix_ms,
        });
        Self {
            reading: Arc::new(reading),
        }
    }

    /// Moves both readings forward by `by`, ending every wait it reaches.
    pub fn advance(&self, by: Duration) {
        let by = u64::try_from(by.as_millis()).unwrap_or(u64::MAX);
        self.reading.send_modify(|reading| {
            reading.monotonic_ms = reading.monotonic_ms.saturating_add(by);
            reading.unix_ms = reading.unix_ms.saturating_add(by);
        });
    }
}

impl LinkClock for ManualLinkClock {
    fn now(&self) -> LinkInstant {
        LinkInstant::from_millis(self.reading.borrow().monotonic_ms)
    }

    fn now_unix_ms(&self) -> u64 {
        self.reading.borrow().unix_ms
    }

    fn sleep_until(&self, at: LinkInstant) -> LinkSleep {
        let mut reading = self.reading.subscribe();
        Box::pin(async move {
            loop {
                if reading.borrow_and_update().monotonic_ms >= at.as_millis() {
                    return;
                }
                if reading.changed().await.is_err() {
                    // The clock is gone: it will never move again.
                    std::future::pending::<()>().await;
                }
            }
        })
    }
}

#[cfg(test)]
#[path = "link_clock_test.rs"]
mod link_clock_test;
