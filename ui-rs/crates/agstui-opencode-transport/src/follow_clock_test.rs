//! Count pending backoffs and dial budgets in a single manually polled follow.
use super::{Duration, METADATA_CALL_BUDGET, ManualLinkClock};
use agentstudio_link_core::{LinkClock, LinkInstant, LinkSleep};
use std::sync::Arc;

#[derive(Default)]
pub(super) struct FollowClock {
    clock: ManualLinkClock,
    backoffs: Arc<()>,
    dial_budgets: Arc<()>,
}

impl FollowClock {
    pub(super) fn advance(&self, by: Duration) {
        self.clock.advance(by);
    }

    pub(super) fn assert_lost(&self, dialing: bool) {
        let backoffs = Arc::strong_count(&self.backoffs) - 1;
        let attempts = Arc::strong_count(&self.dial_budgets) - 1;
        assert_eq!((backoffs, attempts), if dialing { (0, 1) } else { (1, 0) });
    }
}

impl LinkClock for FollowClock {
    fn now(&self) -> LinkInstant {
        self.clock.now()
    }

    fn now_unix_ms(&self) -> u64 {
        self.clock.now_unix_ms()
    }

    fn sleep_until(&self, at: LinkInstant) -> LinkSleep {
        let sleep = self.clock.sleep_until(at);
        let delay = Duration::from_millis(at.as_millis().saturating_sub(self.now_unix_ms()));
        // While Lost, observe is the only metadata call on this isolated task.
        let counter = if delay == METADATA_CALL_BUDGET {
            &self.dial_budgets
        } else if matches!(delay.as_millis(), 1000 | 2000 | 4000 | 8000 | 16000 | 30000) {
            &self.backoffs
        } else {
            return sleep;
        };
        let pending = Arc::downgrade(counter);
        Box::pin(async move {
            let marker = pending.upgrade().unwrap();
            sleep.await;
            drop(marker);
        })
    }
}
