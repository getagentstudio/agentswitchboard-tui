//! The gateway's remote side: what it reads from Central and, through the
//! link, from the daemon on the session's Mac.

pub mod broker_credential_provider;
pub mod broker_peer_directory_feed;

pub mod central_person_link;
pub mod central_session_list;
mod central_tls;
mod follow_output_queue;
pub mod gateway_link_reconnector;
pub mod gateway_reconnect_plan;
mod link_command_outbound;
mod link_command_owner;
mod link_command_views;
pub mod link_follow_observations;
pub mod link_inspect_search;
pub mod link_page_calls;
mod link_serving_state;
pub mod link_session_addresses;
mod link_session_driving;
pub mod link_session_source;
pub mod person_link_approvals;
pub mod person_link_session_create;
pub mod person_link_session_list;
pub mod person_link_settings;
pub mod person_link_ticket_refresh;
pub mod remote_cli_config;
mod router_command_replies;

#[cfg(feature = "staged-bearer-file")]
pub mod staged_bearer_file;
