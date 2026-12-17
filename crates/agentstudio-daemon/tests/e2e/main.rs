//! V2 on a live link (gw/DEL-02): a fake `/mcp/session` Router verifying
//! real ML-DSA-65 tickets, the real daemon over stock tokio-quiche, the real
//! gateway end with its `LinkSessionSource`, and Central's session list.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "fixtures and harness helpers fail at the test site; clippy.toml relaxes these only inside #[test] bodies"
)]

mod central_feeds_scene;
mod central_link_fixture;
mod central_list_fixture;
mod central_ticket_fixture;
mod cli_central_feeds;
mod cli_gateway_redial;
mod cli_live_link;
mod cli_process_scene;
mod fake_router_calls;
mod fake_router_sessions;
mod fake_session_router;
mod gateway_socket_client;
mod live_link_scene;
mod paired_link_timing;
mod row_oracles;
mod v2_addendum_cases;
mod v2_idle_link;
mod v2_live_link;
mod v2_reconnect_baselines;
mod v2_router_restarts;
mod v9_switching;
