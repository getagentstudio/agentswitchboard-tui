//! Desktop OpenCode adapter for the inherited launcher relay.
//!
//! Drive the future returned by `Fd3MuxClient::new` on the desktop runtime.
//! Compose `SwitchboardTransport` with the resulting gateway backend, an
//! injected clock and UUIDv7 source. Install both refusing connectors when
//! mounting the shell directly. This library starts no discovery worker.

mod account_transport;
mod answer_events;
mod answer_labels;
mod approval_forms;
mod approval_reads;
mod approval_routes;
mod assistant_content;
mod attached_session;
mod tab_activity;
mod tab_store;
mod usage_readings;
pub use agstui_driving_core::TabMark;
pub use tab_store::TabStore;
mod attachment_upload;
mod attachment_validation;
mod chat_state;
mod choices;
mod client_catalog;
mod client_dispatch;
mod client_selection;
pub use client_selection::PickerDetails;
mod command_routes;
mod effort_draft;
mod execution_record;
mod fd3_gateway_backend;
mod fd3_http_client;
mod fd3_mux_client;
mod fd3_mux_protocol;
mod file_mentions;
mod first_page;
mod first_window;
mod follow_recovery;
mod fork_origin;
mod fork_question;
pub use fork_question::SideQuestion;
mod gateway_envelope;
mod gateway_events;
mod line_diff;
mod missed_messages;
mod mode_change;
mod model_draft;
mod opencode_route_table;
pub use opencode_route_table::{Answer, Capability};
mod opencode_transport;
mod page_cursors;
mod page_exchange;
mod page_in_flight;
mod page_steps;
mod patch_files;
mod pending_tools;
mod plain_rows;
mod projection_pages;
mod projection_store_bridge;
mod prompt_files;
mod prompt_recovery;
mod refusing_connectors;
mod returned_files;
mod search_jump;
mod session_actions;
mod session_catalog;
mod session_events;
mod session_execution;
mod session_folder;
mod session_names;
mod session_settings;
mod session_start;
mod skill_prompt;
mod tool_parts;
mod transcript_rows;

#[cfg(test)]
#[path = "route_backend_test.rs"]
mod route_backend;

#[cfg(test)]
#[path = "scripted_pages_test.rs"]
mod scripted_pages;

pub use agstui_projection::router_reason_words::DISCONNECTED;
pub use agstui_projection::router_reason_words::{REQUEST_FAILED, UNKNOWN_OUTCOME, request_reason};
pub use attachment_upload::{PdfRefusal, UPLOAD_CANCELLED};
pub use client_catalog::READ_FAILED;
pub use client_selection::HomeTarget;
pub use fd3_gateway_backend::Fd3GatewayBackend;
pub use fd3_http_client::{Fd3HttpClient, HttpResponse, MAX_HEADER_BYTES, Method};
pub use fd3_mux_client::{Fd3MuxClient, RelayStream};
pub use fd3_mux_protocol::{
    MAX_CHUNK_BYTES, MAX_CONCURRENT_STREAMS, MAX_STREAM_BUFFER_BYTES, RelayError,
};
pub use opencode_transport::{LaunchLookup, SwitchboardTransport};
pub use projection_store_bridge::{BridgeError, ProjectionStoreBridge};
pub use refusing_connectors::{RefusingClientMcpConnector, RefusingPtyConnector};
pub use search_jump::{JumpRefusal, SearchJump};
pub use session_folder::UNREPORTED_FOLDER;
