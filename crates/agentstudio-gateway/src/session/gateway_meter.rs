//! Live Gateway counters for page reads, searches, source reads and the shared read slots.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use tokio::sync::{Semaphore, SemaphorePermit};
use tokio_util::sync::CancellationToken;

/// Concurrent page reads and searches the Gateway runs at once (`R30`).
pub const READ_SLOTS: usize = 3;

#[derive(Debug, Default)]
pub struct GatewayMeter {
    pub page_requests_total: AtomicU64,
    pub source_reads_total: AtomicU64,
    pub source_cancels_total: AtomicU64,
    pub search_requests_total: AtomicU64,
    pub active_slots: AtomicU64,
}

impl GatewayMeter {
    pub fn count(counter: &AtomicU64) {
        counter.fetch_add(1, Ordering::SeqCst);
    }

    pub fn read(counter: &AtomicU64) -> u64 {
        counter.load(Ordering::SeqCst)
    }
}

/// The one bounded slot pool page reads and searches share.
#[derive(Debug)]
pub struct ReadSlots {
    semaphore: Semaphore,
    meter: Arc<GatewayMeter>,
}

impl ReadSlots {
    pub fn new(meter: Arc<GatewayMeter>) -> Self {
        Self {
            semaphore: Semaphore::new(READ_SLOTS),
            meter,
        }
    }

    /// Wait for a free slot, or give up when the reader cancels.
    pub async fn acquire(&self, cancellation: &CancellationToken) -> Option<ReadSlot<'_>> {
        let permit = tokio::select! {
            () = cancellation.cancelled() => return None,
            permit = self.semaphore.acquire() => permit.ok()?,
        };
        self.meter.active_slots.fetch_add(1, Ordering::SeqCst);
        Some(ReadSlot {
            _permit: permit,
            meter: &self.meter,
        })
    }
}

pub struct ReadSlot<'slots> {
    _permit: SemaphorePermit<'slots>,
    meter: &'slots GatewayMeter,
}

impl Drop for ReadSlot<'_> {
    fn drop(&mut self) {
        self.meter.active_slots.fetch_sub(1, Ordering::SeqCst);
    }
}

/// One source read: counted when it starts, and counted as cancelled (with its token
/// cancelled so the source stops) when it is dropped before it answered.
pub struct SourceReadGuard {
    meter: Arc<GatewayMeter>,
    token: CancellationToken,
    answered: bool,
}

impl SourceReadGuard {
    pub fn start(meter: Arc<GatewayMeter>, parent: &CancellationToken) -> Self {
        GatewayMeter::count(&meter.source_reads_total);
        Self {
            meter,
            token: parent.child_token(),
            answered: false,
        }
    }

    pub fn token(&self) -> CancellationToken {
        self.token.clone()
    }

    pub fn answered(mut self) {
        self.answered = true;
    }
}

impl Drop for SourceReadGuard {
    fn drop(&mut self) {
        if !self.answered {
            self.token.cancel();
            GatewayMeter::count(&self.meter.source_cancels_total);
        }
    }
}
