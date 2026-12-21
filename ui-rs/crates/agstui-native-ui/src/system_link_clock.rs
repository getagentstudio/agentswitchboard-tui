//! Desktop clock adapter. The gateway's adapter lives in its QUIC binding,
//! which would bring the entire gateway network stack into the UI process.
use agentstudio_link_core::{LinkClock, LinkInstant, LinkSleep};
use rustix::time::{ClockId, clock_gettime};
use std::time::Duration;

pub(crate) struct SystemLinkClock {
    origin: LinkInstant,
    unix_ms: u64,
}

fn millis(id: ClockId) -> u64 {
    let stamp = clock_gettime(id);
    u64::try_from(stamp.tv_sec)
        .unwrap_or_default()
        .saturating_mul(1000)
        .saturating_add(u64::try_from(stamp.tv_nsec).unwrap_or_default() / 1_000_000)
}
impl SystemLinkClock {
    pub fn starting_now() -> Self {
        Self {
            origin: LinkInstant::from_millis(millis(ClockId::Monotonic)),
            unix_ms: millis(ClockId::Realtime),
        }
    }
}
impl LinkClock for SystemLinkClock {
    fn now(&self) -> LinkInstant {
        LinkInstant::from_millis(millis(ClockId::Monotonic))
    }
    fn now_unix_ms(&self) -> u64 {
        self.unix_ms.saturating_add(
            self.now()
                .as_millis()
                .saturating_sub(self.origin.as_millis()),
        )
    }
    fn sleep_until(&self, at: LinkInstant) -> LinkSleep {
        let remaining = at.as_millis().saturating_sub(self.now().as_millis());
        Box::pin(futures_timer::Delay::new(Duration::from_millis(remaining)))
    }
}
