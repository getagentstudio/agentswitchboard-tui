//! The gateway's remote side: what it reads from Central and, through the
//! link, from the daemon on the session's Mac.

pub mod broker_credential_provider;
pub mod broker_peer_directory_feed;

pub mod central_person_link;
pub mod central_session_list;
pub(crate) mod central_tls;
pub use agentstudio_gateway_core::remote::{
    gateway_link_reconnector, gateway_reconnect_plan, link_follow_observations,
    link_inspect_search, link_page_calls, link_session_addresses, login_pause,
};
pub mod link_session_source;
pub(crate) mod machine_link_tasks;
pub mod multi_machine_link_pool;
pub mod multi_machine_link_router;
pub(crate) mod observation_dialer;
pub mod person_link_approvals;
pub mod person_link_session_create;
pub mod person_link_session_list;
pub mod person_link_settings;
pub mod person_link_ticket_refresh;
pub mod person_login_watch;
pub mod remote_cli_config;

#[cfg(feature = "staged-bearer-file")]
pub mod staged_bearer_file;
