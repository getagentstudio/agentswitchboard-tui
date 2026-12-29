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

#[cfg(feature = "staged-authority")]
mod central_authority_snapshot;
#[cfg(feature = "staged-authority")]
mod central_feeds_scene;
#[cfg(feature = "staged-authority")]
mod central_link_fixture;
mod central_list_fixture;
mod central_ticket_fixture;
#[cfg(not(feature = "staged-authority"))]
mod cli_auto_refusals;
#[cfg(feature = "staged-authority")]
mod cli_central_feeds;
#[cfg(feature = "staged-authority")]
mod cli_daemon_telemetry;
#[cfg(feature = "staged-authority")]
mod cli_gateway_redial;
#[cfg(feature = "staged-authority")]
mod cli_live_link;
#[cfg(feature = "staged-authority")]
mod cli_process_scene;
#[cfg(not(feature = "staged-authority"))]
mod cli_production_refusals;
mod fake_router_calls;
mod fake_router_sessions;
mod fake_session_router;
mod fixture_isolation;
#[cfg(feature = "staged-authority")]
mod gateway_socket_client;
#[cfg(feature = "staged-authority")]
mod launcher_chain;
mod live_link_scene;
mod older_router;
mod paired_link_timing;
mod row_oracles;
#[cfg(target_os = "macos")]
mod sealed_info_plist;
mod signed_process;
#[cfg(feature = "staged-authority")]
mod two_mac_far_runner;
mod upload_resume;
mod v2_addendum_cases;
mod v2_idle_link;
mod v2_live_link;
mod v2_reconnect_baselines;
mod v2_router_restarts;
mod v9_switching;
#[cfg(all(feature = "staged-authority", debug_assertions))]
mod zero_config_chain;
