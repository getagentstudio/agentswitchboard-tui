//! V8 and V13 (gw/DEL-03): the link on real sockets with stock tokio-quiche
//! and BBR v2, a scripted source in place of the Router.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "fixtures and harness helpers fail at the test site; clippy.toml relaxes these only inside #[test] bodies"
)]

mod shaped_relay;
mod socket_harness;
mod v13_negative_controls;
mod v8_shaped_path;
mod v8_signed_peers;
mod v8_socket_boundaries;
mod v8_stock_sockets;
