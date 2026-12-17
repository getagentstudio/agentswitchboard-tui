//! The one clock the machines read: a monotonic instant passed in by the
//! caller. No machine reads wall-clock or Tokio time.

use std::time::Duration;

/// A point on the caller's monotonic clock, in milliseconds since an
/// arbitrary origin the caller chooses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LinkInstant(u64);

impl LinkInstant {
    pub const fn from_millis(millis: u64) -> Self {
        Self(millis)
    }

    pub const fn as_millis(self) -> u64 {
        self.0
    }

    /// This instant moved later by `duration`, saturating at the clock's end.
    pub fn after(self, duration: Duration) -> Self {
        let millis = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
        Self(self.0.saturating_add(millis))
    }

    /// True once this instant is at or past `deadline`.
    pub fn has_reached(self, deadline: Self) -> bool {
        self >= deadline
    }
}
