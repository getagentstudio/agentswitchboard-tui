//! The daemon socket closes after each HTTP response. Match the peer's token bucket
//! across all links, and keep a place occupied until the HTTP driver actually ends.
use agentstudio_link_core::{LinkClock, LinkInstant};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio::sync::Notify;

const BURST: u64 = 32;
const REFILL_MS: u64 = 125;
const OPEN_LIMIT: usize = 32;
const UPLOAD_RESERVE: u64 = 12;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) enum Priority {
    Person,
    Front,
    Background,
    Upload,
}

struct Waiter {
    class: Priority,
    turn: Arc<Notify>,
}
struct Allowance {
    credit_ms: u64,
    updated: LinkInstant,
    open: usize,
    queue: VecDeque<Waiter>,
}
impl Allowance {
    fn wake_head(&self) {
        if let Some(head) = self.queue.front() {
            head.turn.notify_one();
        }
    }
}
pub(super) struct RouterAdmission {
    clock: Arc<dyn LinkClock>,
    allowance: Mutex<Allowance>,
}
impl std::fmt::Debug for RouterAdmission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RouterAdmission")
    }
}
impl RouterAdmission {
    pub(super) fn new(clock: Arc<dyn LinkClock>) -> Self {
        let updated = clock.now();
        Self {
            clock,
            allowance: Mutex::new(Allowance {
                credit_ms: BURST * REFILL_MS,
                updated,
                open: 0,
                queue: VecDeque::new(),
            }),
        }
    }
    fn lock(&self) -> MutexGuard<'_, Allowance> {
        self.allowance
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    pub(super) async fn enter(self: &Arc<Self>, class: Priority) -> ConnectionPlace {
        let turn = Arc::new(Notify::new());
        let mut place = ConnectionPlace {
            gate: self.clone(),
            waiting: Some(turn.clone()),
        };
        {
            let mut state = self.lock();
            let index = state.queue.partition_point(|queued| queued.class <= class);
            state.queue.insert(
                index,
                Waiter {
                    class,
                    turn: turn.clone(),
                },
            );
        }
        loop {
            let deadline = {
                let mut state = self.lock();
                if state.open >= OPEN_LIMIT
                    || !state
                        .queue
                        .front()
                        .is_some_and(|head| Arc::ptr_eq(&turn, &head.turn))
                {
                    None
                } else {
                    let now = self.clock.now();
                    let elapsed = now.as_millis().saturating_sub(state.updated.as_millis());
                    state.updated = now;
                    state.credit_ms = state
                        .credit_ms
                        .saturating_add(elapsed)
                        .min(BURST * REFILL_MS);
                    let required = if class == Priority::Upload {
                        (UPLOAD_RESERVE + 1) * REFILL_MS
                    } else {
                        REFILL_MS
                    };
                    if state.credit_ms >= required {
                        state.credit_ms -= REFILL_MS;
                        state.open += 1;
                        state.queue.pop_front();
                        place.waiting = None;
                        state.wake_head();
                        return place;
                    }
                    Some(now.after(Duration::from_millis(required - state.credit_ms)))
                }
            };
            if let Some(deadline) = deadline {
                tokio::select! {
                    ()=turn.notified()=>{},
                    ()=self.clock.sleep_until(deadline)=>{}
                }
            } else {
                turn.notified().await;
            }
        }
    }
}
pub(super) struct ConnectionPlace {
    gate: Arc<RouterAdmission>,
    waiting: Option<Arc<Notify>>,
}
impl Drop for ConnectionPlace {
    fn drop(&mut self) {
        let mut state = self.gate.lock();
        if let Some(turn) = &self.waiting {
            state.queue.retain(|other| !Arc::ptr_eq(turn, &other.turn));
        } else {
            state.open -= 1;
        }
        state.wake_head();
    }
}
