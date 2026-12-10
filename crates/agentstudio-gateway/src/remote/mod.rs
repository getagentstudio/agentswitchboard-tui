//! The gateway's remote side: what it reads from Central and, through the
//! link, from the daemon on the session's Mac.

pub mod central_session_list;
pub mod link_follow_observations;
pub mod link_inspect_search;
pub mod link_page_calls;
pub mod link_session_addresses;
pub mod link_session_source;
pub mod remote_cli_config;
