pub use agentstudio_link_core::{LinkClock, LinkInstant, LinkSleep, instant_at_unix_ms};
pub fn sleep_for(clock: &dyn LinkClock, duration: std::time::Duration) -> LinkSleep {
    clock.sleep_until(clock.now().after(duration))
}
