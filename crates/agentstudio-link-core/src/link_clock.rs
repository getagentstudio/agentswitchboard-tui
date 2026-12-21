use crate::LinkInstant;
use std::{future::Future, pin::Pin, time::Duration};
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
