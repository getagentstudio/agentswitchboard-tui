//! The one clock the link reads and waits on, injected into both sides and
//! into the transport binding.
//!
//! `TokioLinkClock` reads Tokio's clock, which a paused or simulated runtime
//! (Turmoil in V6) controls; nothing in the link reads the wall clock or
//! sleeps on Tokio's time except through it.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use agentstudio_link_core::LinkInstant;
use tokio::time::Instant;

/// A wait on the link's clock, ready once the clock reaches its instant.
pub type LinkSleep = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

pub trait LinkClock: Send + Sync + 'static {
    fn now(&self) -> LinkInstant;
    /// A wait that ends once this clock reaches `at`: the only way the link
    /// waits on time (keepalives, idle turns, machine deadlines).
    fn sleep_until(&self, at: LinkInstant) -> LinkSleep;
}

/// Milliseconds since the clock was made, on Tokio's clock.
#[derive(Clone, Copy, Debug)]
pub struct TokioLinkClock {
    origin: Instant,
}

impl TokioLinkClock {
    pub fn starting_now() -> Self {
        Self {
            origin: Instant::now(),
        }
    }
}

impl LinkClock for TokioLinkClock {
    fn now(&self) -> LinkInstant {
        let elapsed = self.origin.elapsed().as_millis();
        LinkInstant::from_millis(u64::try_from(elapsed).unwrap_or(u64::MAX))
    }

    fn sleep_until(&self, at: LinkInstant) -> LinkSleep {
        Box::pin(tokio::time::sleep_until(
            self.origin + Duration::from_millis(at.as_millis()),
        ))
    }
}
