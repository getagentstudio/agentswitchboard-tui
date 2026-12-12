//! One bounded live follow. Its terminal signal never competes for a data slot.
use std::sync::{
    Arc,
    atomic::{AtomicU8, AtomicUsize, Ordering},
};

use agentstudio_gateway_contract::observation_records::{
    Cursor, EndReason, GapReason, SessionObservation,
};
use agentstudio_link_core::FollowEffect;
use agentstudio_link_quiche::GatewayOutput;
use agentstudio_link_wire::{EventNumber, FollowStart};
use tokio::sync::mpsc;

pub const DEFAULT_FOLLOW_QUEUE_MAX_BYTES: usize =
    agentstudio_link_wire::wire_limits::GATEWAY_OUTPUT_QUEUE_BYTES;
pub const DEFAULT_FOLLOW_QUEUE_MAX_ITEMS: usize = 256;

#[derive(Clone, Copy, Debug)]
pub struct FollowQueueLimits {
    pub max_items: usize,
    pub max_bytes: usize,
}

impl Default for FollowQueueLimits {
    fn default() -> Self {
        Self {
            max_items: DEFAULT_FOLLOW_QUEUE_MAX_ITEMS,
            max_bytes: DEFAULT_FOLLOW_QUEUE_MAX_BYTES,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum FollowStop {
    Lag = 1,
    Replaced = 2,
    Lost = 3,
    NotAdmitted = 4,
}

impl FollowStop {
    pub(super) fn observation(self, cursor: Cursor) -> SessionObservation {
        match self {
            Self::Lag => SessionObservation::Gap {
                cursor,
                reason: GapReason::Lag,
            },
            Self::Replaced => SessionObservation::Ended(EndReason::Closed),
            Self::Lost => SessionObservation::Ended(EndReason::Lost),
            Self::NotAdmitted => SessionObservation::Ended(EndReason::NotAdmitted),
        }
    }
}

/// Before the opening cut, data belongs to the previous follow.
pub(super) struct FollowRoute {
    pub(super) id: u64,
    pub(super) opening_after: Option<EventNumber>,
    pub(super) sink: FollowQueueSender,
}

impl FollowRoute {
    pub(super) fn forward(&mut self, output: GatewayOutput) -> Result<(), FollowStop> {
        if let Some(after) = self.opening_after {
            if matches!(output, GatewayOutput::Follow(FollowEffect::OpenAttempt(FollowStart::After { position })) if position == after)
            {
                self.opening_after = None;
            }
            return Ok(());
        }
        self.sink.try_push(output)
    }
}

pub(super) enum FollowDelivery {
    Output(GatewayOutput),
    Stopped(FollowStop),
    Closed,
}

enum FollowFeed {
    Output(GatewayOutput),
}

// A failed send, a receive and a discarded backlog all release the same reservation.
struct Reservation {
    queued: Arc<AtomicUsize>,
    bytes: usize,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.queued.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

pub(super) struct FollowQueueSender {
    sender: mpsc::Sender<(FollowFeed, Reservation)>,
    queued_bytes: Arc<AtomicUsize>,
    limits: FollowQueueLimits,
    stop: Arc<AtomicU8>,
}

pub(super) struct FollowQueueReceiver {
    receiver: mpsc::Receiver<(FollowFeed, Reservation)>,
    stop: Arc<AtomicU8>,
}

pub(super) fn follow_queue(limits: FollowQueueLimits) -> (FollowQueueSender, FollowQueueReceiver) {
    let (sender, receiver) = mpsc::channel(limits.max_items.max(1));
    let stop = Arc::new(AtomicU8::new(0));
    (
        FollowQueueSender {
            sender,
            queued_bytes: Arc::default(),
            limits,
            stop: stop.clone(),
        },
        FollowQueueReceiver { receiver, stop },
    )
}

fn queued_bytes_for(output: &GatewayOutput) -> usize {
    let carried = match output {
        GatewayOutput::LiveEvent { frame, .. } | GatewayOutput::LivePiece { frame } => frame.len(),
        GatewayOutput::PagePublished { page, .. } => page.storage_bytes(),
        _ => 0,
    };
    size_of::<GatewayOutput>() + carried
}

impl FollowQueueSender {
    /// On overflow the caller retires the route, waking a waiting reader by dropping the sender.
    pub(super) fn try_push(&self, output: GatewayOutput) -> Result<(), FollowStop> {
        let bytes = queued_bytes_for(&output);
        if self.limits.max_items == 0
            || self
                .queued_bytes
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                    used.checked_add(bytes)
                        .filter(|total| *total <= self.limits.max_bytes)
                })
                .is_err()
        {
            return Err(FollowStop::Lag);
        }
        let reservation = Reservation {
            queued: self.queued_bytes.clone(),
            bytes,
        };
        match self
            .sender
            .try_send((FollowFeed::Output(output), reservation))
        {
            Ok(()) | Err(mpsc::error::TrySendError::Closed(_)) => Ok(()),
            Err(mpsc::error::TrySendError::Full(_)) => Err(FollowStop::Lag),
        }
    }

    pub(super) fn stop(self, reason: FollowStop) {
        self.stop.store(reason as u8, Ordering::Release);
    }
}

impl FollowQueueReceiver {
    pub(super) async fn recv(&mut self) -> FollowDelivery {
        let next = self.receiver.recv().await;
        let reason = match self.stop.load(Ordering::Acquire) {
            1 => FollowStop::Lag,
            2 => FollowStop::Replaced,
            3 => FollowStop::Lost,
            4 => FollowStop::NotAdmitted,
            _ => {
                return match next {
                    Some((FollowFeed::Output(output), _)) => FollowDelivery::Output(output),
                    None => FollowDelivery::Closed,
                };
            }
        };
        while self.receiver.try_recv().is_ok() {}
        FollowDelivery::Stopped(reason)
    }
}

#[cfg(test)]
#[path = "follow_output_queue_test.rs"]
mod tests;
