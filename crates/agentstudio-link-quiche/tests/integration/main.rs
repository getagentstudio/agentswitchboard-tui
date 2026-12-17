//! V6: the real gateway and daemon sides against each other over a
//! simulated network (Turmoil); only the transport, the Router and the
//! plugin's witness answers are stand-ins (D17). Also the gateway's queue to
//! the screen, driven turn by turn without a network.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "fixtures and harness helpers fail at the test site; clippy.toml relaxes these only inside #[test] bodies"
)]

mod floor_refusal_delivery;
mod follow_attempt_confirmation;
mod gateway_harness;
mod gateway_queue;
mod mux_transport;
mod remembered_requests;
mod turmoil_fences;
mod turmoil_follows;
mod turmoil_harness;
mod turmoil_pages;
mod turmoil_source_hooks;
