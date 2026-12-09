//! V6: the real gateway and daemon sides against each other over a
//! simulated network (Turmoil); only the transport, the Router and the
//! plugin's witness answers are stand-ins (D17).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod floor_refusal_delivery;
mod gateway_harness;
mod gateway_queue;
mod mux_transport;
mod turmoil_fences;
mod turmoil_link;
