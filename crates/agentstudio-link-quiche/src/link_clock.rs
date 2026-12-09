//! The one clock the link reads, injected into both sides.
//!
//! `TokioLinkClock` reads Tokio's clock, which a paused or simulated runtime
//! (Turmoil in V6) controls; nothing in the link reads the wall clock.

use agentstudio_link_core::LinkInstant;
use tokio::time::Instant;

pub trait LinkClock: Send + Sync + 'static {
    fn now(&self) -> LinkInstant;
    /// The Tokio instant for a link instant, for scheduling a wake.
    fn tokio_instant(&self, at: LinkInstant) -> Instant;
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

    fn tokio_instant(&self, at: LinkInstant) -> Instant {
        self.origin + std::time::Duration::from_millis(at.as_millis())
    }
}
