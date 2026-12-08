//! The queue from the gateway to the screen (the shim), counted in the
//! gateway's tracked link memory (A6 counts "the queue to the screen"): an
//! output's bytes are added when the link emits it and taken off when the
//! shim receives it. The queue has a ceiling, `GATEWAY_OUTPUT_QUEUE_BYTES`:
//! the gateway asks `has_room_for` before it hands a page on or reads live
//! text, and waits while the shim is not reading.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use agentstudio_link_wire::RouterFrame;
use agentstudio_link_wire::limits::GATEWAY_OUTPUT_QUEUE_BYTES;
use tokio::sync::mpsc;

use crate::gateway::GatewayOutput;

/// The link's sending end of the queue.
#[derive(Debug)]
pub(crate) struct OutputQueue {
    sender: mpsc::UnboundedSender<GatewayOutput>,
    queued_bytes: Arc<AtomicUsize>,
}

/// The shim's receiving end of the queue.
#[derive(Debug)]
pub struct GatewayOutputs {
    receiver: mpsc::UnboundedReceiver<GatewayOutput>,
    queued_bytes: Arc<AtomicUsize>,
}

pub(crate) fn output_queue() -> (OutputQueue, GatewayOutputs) {
    let (sender, receiver) = mpsc::unbounded_channel();
    let queued_bytes = Arc::new(AtomicUsize::new(0));
    (
        OutputQueue {
            sender,
            queued_bytes: queued_bytes.clone(),
        },
        GatewayOutputs {
            receiver,
            queued_bytes,
        },
    )
}

/// What one output holds while it waits: its own size plus the bytes of
/// the items or frame it carries.
fn queued_size(output: &GatewayOutput) -> usize {
    let carried = match output {
        GatewayOutput::PagePublished { page, .. } => page.items.iter().map(RouterFrame::len).sum(),
        GatewayOutput::LiveEvent { frame, .. } => frame.len(),
        _ => 0,
    };
    std::mem::size_of::<GatewayOutput>() + carried
}

impl OutputQueue {
    pub(crate) fn send(&self, output: GatewayOutput) {
        let bytes = queued_size(&output);
        // Counted before it can be received, so the count never goes below
        // what the shim takes off.
        self.queued_bytes.fetch_add(bytes, Ordering::SeqCst);
        if self.sender.send(output).is_err() {
            // Nobody is watching any more: nothing waits in the queue.
            self.queued_bytes.fetch_sub(bytes, Ordering::SeqCst);
        }
    }

    pub(crate) fn queued_bytes(&self) -> usize {
        self.queued_bytes.load(Ordering::SeqCst)
    }

    /// True if an output carrying `carried` bytes fits the queue's ceiling
    /// now. The link waits rather than queue past it (R14).
    pub(crate) fn has_room_for(&self, carried: usize) -> bool {
        self.queued_bytes() + std::mem::size_of::<GatewayOutput>() + carried
            <= GATEWAY_OUTPUT_QUEUE_BYTES
    }
}

impl GatewayOutputs {
    /// The next output, once the link has emitted one.
    pub async fn recv(&mut self) -> Option<GatewayOutput> {
        let output = self.receiver.recv().await?;
        self.queued_bytes
            .fetch_sub(queued_size(&output), Ordering::SeqCst);
        Some(output)
    }

    /// Bytes emitted and not yet received.
    pub fn queued_bytes(&self) -> usize {
        self.queued_bytes.load(Ordering::SeqCst)
    }
}
