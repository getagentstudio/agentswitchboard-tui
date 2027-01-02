//! Portable state transitions and backend calls for driving gateway sessions.
pub mod account_switch_machine;
mod approval_tracking;
mod backend_port;
mod choices;
pub mod client_capability;
mod command_request;
mod command_tracking;
mod drive_types;
mod driving_core;
pub use choices::session_choices;
pub use session_choices::SessionChoices;
mod paging;
pub use paging::transcript_paging;
pub use transcript_paging::TranscriptPaging;
mod session_key;
mod session_state;
pub use session_state::DirectoryState;
pub mod writing_book;

pub use backend_port::{
    APPROVAL_CALL_BUDGET, BackendError, COMMAND_CALL_BUDGET, CapabilitiesResult,
    GatewayBackendPort, METADATA_CALL_BUDGET, ObservationStream, SESSION_LIST_CALL_BUDGET,
    run_with_budget,
};
pub use command_request::{
    CommandValidationError, ValidatedCommandRequest, ValidatedInterruptRequest,
};
pub use drive_types::{
    ApprovalListState, ApprovalSlot, BodyRangeState, CapabilitiesSlot, CapabilitiesState,
    CommandKind, CommandLifecycle, CommandReplyOrigin, DecisionKey, DriveEffect, DriveEvent,
    DriveRejection, PendingCreate, PendingDecision, SessionListViewState, TrackedCommand,
};
pub use driving_core::DrivingCore;

#[cfg(test)]
#[path = "drive_fixtures_test.rs"]
mod fixtures;

#[cfg(test)]
#[path = "approval_history_test.rs"]
mod approval_history;

#[cfg(test)]
#[path = "drive_history_test.rs"]
mod history;

#[cfg(test)]
#[path = "drive_oracle_test.rs"]
mod oracle;

#[cfg(test)]
#[path = "session_history_test.rs"]
mod session_history;

mod tab_mark;
pub use tab_mark::TabMark;

mod chat_connection;
pub use chat_connection::{ChatConnection, LossCause};
