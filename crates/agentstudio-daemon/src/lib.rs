//! The daemon on the session's Mac (M2, M10): it accepts the gateway's link
//! for its own machine, verifies Central's signed workspace ticket locally and
//! carries each admitted read to the Router's `/mcp/session`, one cancellable
//! read per request.
//!
//! `paired_timing` is the estimator the feels-local comparison (R41, D19)
//! reports with; it lives here beside the link it times.

#[cfg(capture_keylogs)]
compile_error!("TLS key logging is prohibited");

mod anchored_parent;
pub mod authority_floor_ledger;
pub mod broker_authority_client;
pub mod broker_peer_registration;
pub mod central_authority_feed;
mod central_authority_session;
pub mod central_machine_link;
pub mod central_person_authority_link;
mod central_tls;
pub mod daemon_auto_launch;
pub mod daemon_bridge_server;
pub mod daemon_broker_reload;
pub mod daemon_cli_config;
pub mod daemon_telemetry;
pub mod machine_link_settings;
pub mod paired_timing;
pub mod peer_diagnostic;
pub mod person_authority_reconnect_plan;
pub mod person_authority_settings;
pub mod router_call_shapes;
pub mod router_command_shapes;
pub mod router_follow_frames;
pub mod router_http_client;
pub mod router_read_bridge;
pub mod router_sse_events;
pub mod router_workspace_binding;
pub mod session_log_workspace_directory;
pub mod session_workspace_directory;
pub mod status_output;
