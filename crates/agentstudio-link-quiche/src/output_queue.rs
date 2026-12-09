//! The queue from the gateway to the screen (the shim), counted in the
//! gateway's tracked link memory (A6 counts "the queue to the screen"): an
//! output's bytes are added when the link emits it and taken off when the
//! shim receives it.
//!
//! `GATEWAY_OUTPUT_QUEUE_BYTES` is a hard ceiling: `send` refuses, and
//! counts, any output that would take the queue past it. Below that, the
//! gateway asks `has_room_for` before it hands a page on or reads live text
//! or control frames, which keeps `GATEWAY_OUTPUT_RESERVE_BYTES` free for
//! the endings and effects the link itself owes the screen (R14). An owed
//! ending the queue refuses is handed back for the gateway to hold.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use agentstudio_link_wire::wire_limits::{
    GATEWAY_OUTPUT_QUEUE_BYTES, GATEWAY_OUTPUT_RESERVE_BYTES,
};
use tokio::sync::mpsc;

use crate::shim_messages::GatewayOutput;

/// The link's sending end of the queue.
#[derive(Debug)]
pub(crate) struct OutputQueue {
    sender: mpsc::UnboundedSender<GatewayOutput>,
    queued_bytes: Arc<AtomicUsize>,
    refused_at_ceiling: AtomicU64,
}

/// Run after the shim takes an output and its room is free: hands the queue
/// what the link still owes the screen.
pub(crate) type DeliverOwedOutputs = Arc<dyn Fn() + Send + Sync>;

/// The shim's receiving end of the queue.
pub struct GatewayOutputs {
    receiver: mpsc::UnboundedReceiver<GatewayOutput>,
    queued_bytes: Arc<AtomicUsize>,
    /// Set by the gateway handle: taking an output also moves held endings
    /// and a held loss into the room it freed, with or without a
    /// connection driving the link (R17, R18).
    deliver_owed_outputs: Option<DeliverOwedOutputs>,
}

impl std::fmt::Debug for GatewayOutputs {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GatewayOutputs")
            .field("queued_bytes", &self.queued_bytes)
            .field(
                "delivers_owed_outputs",
                &self.deliver_owed_outputs.is_some(),
            )
            .finish()
    }
}

/// An output the queue did not take, handed back: it would have passed the
/// ceiling. The gateway holds what it owes the screen and tries again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct QueueAtCeiling(pub(crate) GatewayOutput);

pub(crate) fn output_queue() -> (OutputQueue, GatewayOutputs) {
    let (sender, receiver) = mpsc::unbounded_channel();
    let queued_bytes = Arc::new(AtomicUsize::new(0));
    (
        OutputQueue {
            sender,
            queued_bytes: queued_bytes.clone(),
            refused_at_ceiling: AtomicU64::new(0),
        },
        GatewayOutputs {
            receiver,
            queued_bytes,
            deliver_owed_outputs: None,
        },
    )
}

/// What one output holds while it waits: its own size plus the bytes of
/// the frame it carries, or a page's items with their slots.
fn queued_size(output: &GatewayOutput) -> usize {
    let carried = match output {
        GatewayOutput::PagePublished { page, .. } => page.storage_bytes(),
        GatewayOutput::LiveEvent { frame, .. } => frame.len(),
        _ => 0,
    };
    std::mem::size_of::<GatewayOutput>() + carried
}

impl OutputQueue {
    /// Queues an output if it fits under the ceiling; otherwise refuses it,
    /// counts the refusal, queues nothing and hands the output back.
    pub(crate) fn send(&self, output: GatewayOutput) -> Result<(), QueueAtCeiling> {
        let bytes = queued_size(&output);
        // Counted before it can be received, so the count never goes below
        // what the shim takes off; reserved only if it stays under the
        // ceiling.
        let reserved =
            self.queued_bytes
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |queued| {
                    queued
                        .checked_add(bytes)
                        .filter(|after| *after <= GATEWAY_OUTPUT_QUEUE_BYTES)
                });
        if reserved.is_err() {
            self.refused_at_ceiling.fetch_add(1, Ordering::SeqCst);
            return Err(QueueAtCeiling(output));
        }
        if self.sender.send(output).is_err() {
            // Nobody is watching any more: nothing waits in the queue.
            self.queued_bytes.fetch_sub(bytes, Ordering::SeqCst);
        }
        Ok(())
    }

    pub(crate) fn queued_bytes(&self) -> usize {
        self.queued_bytes.load(Ordering::SeqCst)
    }

    /// Outputs refused so far because they would have passed the ceiling.
    pub(crate) fn refused_at_ceiling(&self) -> u64 {
        self.refused_at_ceiling.load(Ordering::SeqCst)
    }

    /// True if an output carrying `carried` bytes fits below the reserve
    /// now. The link waits rather than take in more from the daemon (R14).
    pub(crate) fn has_room_for(&self, carried: usize) -> bool {
        self.queued_bytes() + std::mem::size_of::<GatewayOutput>() + carried
            <= GATEWAY_OUTPUT_QUEUE_BYTES - GATEWAY_OUTPUT_RESERVE_BYTES
    }
}

impl GatewayOutputs {
    /// The next output, once the link has emitted one. Taking it frees its
    /// room, into which what the link still owes the screen is moved at
    /// once, so the shim's ordinary reading delivers held endings and a held
    /// loss even after the connection that would have driven the link is
    /// gone.
    pub async fn recv(&mut self) -> Option<GatewayOutput> {
        let output = self.receiver.recv().await?;
        self.queued_bytes
            .fetch_sub(queued_size(&output), Ordering::SeqCst);
        // Run with nothing of the queue borrowed: the drain takes the
        // gateway's own lock and sends on the queue's other end.
        if let Some(deliver_owed_outputs) = &self.deliver_owed_outputs {
            deliver_owed_outputs();
        }
        Some(output)
    }

    /// What taking an output runs next, set once by the gateway handle.
    pub(crate) fn deliver_owed_outputs_on_take(&mut self, deliver: DeliverOwedOutputs) {
        self.deliver_owed_outputs = Some(deliver);
    }

    /// Bytes emitted and not yet received.
    pub fn queued_bytes(&self) -> usize {
        self.queued_bytes.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
#[path = "output_queue_test.rs"]
mod output_queue_test;
