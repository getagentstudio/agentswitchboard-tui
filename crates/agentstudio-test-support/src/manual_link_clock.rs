//! Manual monotonic and UTC time with a shared millisecond origin.
use agentstudio_link_core::{LinkClock, LinkInstant, LinkSleep};
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard},
    task::{Context, Poll, Waker},
    time::Duration,
};

#[derive(Default)]
struct ClockState {
    now: LinkInstant,
    waiters: Vec<Waiter>,
}

struct Waiter {
    deadline: LinkInstant,
    id: Arc<()>,
    waker: Waker,
}

#[derive(Clone, Default)]
pub struct ManualLinkClock {
    state: Arc<Mutex<ClockState>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl ManualLinkClock {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn advance(&self, by: Duration) {
        let ready: Vec<Waker> = {
            let mut state = lock(&self.state);
            state.now = state.now.after(by);
            let now = state.now;
            state
                .waiters
                .extract_if(.., |waiter| now.has_reached(waiter.deadline))
                .map(|waiter| waiter.waker)
                .collect()
        };
        // A wake may immediately poll another sleep on this clock.
        for waker in ready {
            waker.wake();
        }
    }
}

impl LinkClock for ManualLinkClock {
    fn now(&self) -> LinkInstant {
        lock(&self.state).now
    }

    fn now_unix_ms(&self) -> u64 {
        self.now().as_millis()
    }

    fn sleep_until(&self, deadline: LinkInstant) -> LinkSleep {
        Box::pin(ManualSleep {
            clock: self.clone(),
            deadline,
            id: Arc::new(()),
        })
    }
}

struct ManualSleep {
    clock: ManualLinkClock,
    deadline: LinkInstant,
    id: Arc<()>,
}

impl Future for ManualSleep {
    type Output = ();
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let mut state = lock(&self.clock.state);
        if state.now.has_reached(self.deadline) {
            return Poll::Ready(());
        }
        if let Some(current) = state
            .waiters
            .iter_mut()
            .find(|w| Arc::ptr_eq(&w.id, &self.id))
        {
            current.waker.clone_from(cx.waker());
        } else {
            state.waiters.push(Waiter {
                id: self.id.clone(),
                deadline: self.deadline,
                waker: cx.waker().clone(),
            });
        }
        Poll::Pending
    }
}

impl Drop for ManualSleep {
    fn drop(&mut self) {
        lock(&self.clock.state)
            .waiters
            .retain(|other| !Arc::ptr_eq(&other.id, &self.id));
    }
}

#[cfg(test)]
#[path = "manual_link_clock_test.rs"]
mod tests;
