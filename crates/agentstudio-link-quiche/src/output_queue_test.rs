use agentstudio_link_wire::{ConnectionNumber, PageEnd, RequestId};
use futures_util::FutureExt;

use super::*;

fn small(index: u64) -> GatewayOutput {
    if index.is_multiple_of(2) {
        GatewayOutput::HelloAccepted {
            connection: ConnectionNumber(1),
        }
    } else {
        GatewayOutput::PageEnded {
            request: RequestId(index),
            end: PageEnd::Cancelled,
        }
    }
}

#[test]
fn small_outputs_sent_to_a_shim_that_never_reads_stop_at_the_ceiling() {
    let (queue, mut outputs) = output_queue();
    let each = std::mem::size_of::<GatewayOutput>();
    let fit = GATEWAY_OUTPUT_QUEUE_BYTES / each;
    let mut taken = 0;
    for index in 0..(fit as u64 + 1_000) {
        match queue.send(small(index)) {
            Ok(()) => taken += 1,
            Err(refused) => assert_eq!(
                refused,
                QueueAtCeiling(small(index)),
                "a refused output is handed back whole"
            ),
        }
        assert!(
            queue.queued_bytes() <= GATEWAY_OUTPUT_QUEUE_BYTES,
            "{} B queued after {index} sends",
            queue.queued_bytes()
        );
    }
    assert_eq!(taken, fit, "the queue takes exactly what fits");
    assert_eq!(queue.refused_at_ceiling(), 1_000);
    assert_eq!(outputs.queued_bytes(), fit * each);

    // The shim takes one: one more fits, and nothing else changed.
    assert!(outputs.recv().now_or_never().flatten().is_some());
    assert_eq!(queue.send(small(0)), Ok(()));
    assert_eq!(
        queue.send(small(0)),
        Err(QueueAtCeiling(small(0))),
        "a refused output is handed back"
    );
    assert_eq!(queue.refused_at_ceiling(), 1_001);
}

#[test]
fn the_reserve_stays_free_for_what_the_link_owes_the_screen() {
    let (queue, _outputs) = output_queue();
    let each = std::mem::size_of::<GatewayOutput>();
    // Fill up to the reserve as the gateway's gates allow.
    let mut index = 0;
    while queue.has_room_for(0) {
        queue.send(small(index)).unwrap();
        index += 1;
    }
    let below_reserve = queue.queued_bytes();
    assert!(below_reserve <= GATEWAY_OUTPUT_QUEUE_BYTES - GATEWAY_OUTPUT_RESERVE_BYTES);
    // Every ending owed in the reserve still fits under the ceiling.
    let owed = GATEWAY_OUTPUT_RESERVE_BYTES / each - 1;
    for request in 0..owed as u64 {
        assert_eq!(queue.send(small(2 * request + 1)), Ok(()));
    }
    assert!(queue.queued_bytes() <= GATEWAY_OUTPUT_QUEUE_BYTES);
    assert_eq!(queue.refused_at_ceiling(), 0);
}
