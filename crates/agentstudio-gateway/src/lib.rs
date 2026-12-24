pub mod approvals;
pub mod fixture;
pub mod gateway_auto_launch;
pub mod gateway_telemetry;
pub mod peer_auth;
pub mod remote;
mod remote_broker_launch;
/// The `--remote-link` process: it wires `remote`'s link source to `unix_http`'s server, so
/// it sits above both rather than inside either.
pub mod remote_link_launch;
pub mod session;
pub mod unix_http;

#[cfg(test)]
#[path = "clock_tracker_test.rs"]
mod clock_tracker;
pub mod desktop_central_transport;
pub mod desktop_clock;
pub mod desktop_diagnostics;
pub mod desktop_lifecycle;
mod desktop_link_dialer;
mod remote_reload_loop;
