use agentstudio_link_core::{LinkClock, LinkInstant, LinkSleep};
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;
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
