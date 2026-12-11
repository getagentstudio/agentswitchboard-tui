//! V8 and V13 (gw/DEL-03): the link on real sockets with stock tokio-quiche
//! and BBR v2, a scripted source in place of the Router.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "fixtures and harness helpers fail at the test site; clippy.toml relaxes these only inside #[test] bodies"
)]

mod hand_over_interposer;
mod raw_link_client;
mod shaped_relay;
mod socket_harness;
mod v13_negative_controls;
mod v15_harness;
mod v15_introduction_core;
mod v15_negative_controls;
mod v15_release_barriers;
mod v15_release_interleaving;
mod v15_replacement_refresh;
mod v15_scene;
mod v16_command_streams;
mod v8_shaped_path;
mod v8_signed_peers;
mod v8_socket_boundaries;
mod v8_stock_sockets;
mod v9_switching;
