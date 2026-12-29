//! The link state machines, as pure code with the clock passed in (M5, M6,
//! M7, M8): connection, follow, page and offer. Events in, decisions out; no
//! socket, no wall clock, no Tokio. The fifth machine, for commands (M4,
//! gw/DEL-05), is `command_call_machine` with the stage machine it owns; the
//! offer machine carries each command stream's reply at rank 1, with at most
//! `UPWARD_STREAM_SLOTS` command streams open at once.
//!
//! There is no credit or allowance ledger anywhere in this crate (D4, R19).

pub mod command_call_machine;
pub mod command_call_types;
pub mod connection_grant;
pub mod connection_machine;
pub mod ended_ids;
pub mod follow_machine;
pub mod handshake_proof;
pub mod link_clock;
pub mod link_instant;
pub mod shim_messages;
pub use handshake_proof::{HandshakeProof, KeyDigest, PresentationRefusal};
pub use link_clock::{LinkClock, LinkSleep, UNREAD_UNIX_ORIGIN_MS, instant_at_unix_ms};
pub use shim_messages::{CommandStreamFailure, GatewayCommand, GatewayOutput};
pub mod offer_machine;
pub mod page_effects;
pub mod page_table;
pub mod peer_directory;
pub mod request_ids;
pub mod stage_piece_plan;
pub mod stage_upload_machine;
pub mod upward_call_queue;

pub use command_call_machine::{
    CommandCallMachine, MAX_LIVE_COMMANDS, MAX_SETTLED_HISTORY, MAX_STATUS_CALLS_PER_COMMAND,
};
pub use command_call_types::{
    AnswerRefusal, CallAnswer, CallStep, CommandAction, CommandEffect, CommandId,
    CommandSettlement, CommandState, ContentFingerprint, OutboundCall, RouterCommandState,
    StatusAskRefusal, SubmitRefusal, UnknownCause,
};
pub use connection_grant::{
    AuthorityFeedEpoch, AuthorityFenceState, CapturedWorkspaceGrant, ConnectionGrant,
    ReadAdmissionRefusal, ReadReleaseFence, ReleaseCutReason, SearchReleaseFence, admit_read,
    admit_search, check_installable, install_or_refresh, try_release, try_release_search,
};
pub use peer_directory::{
    DirectoryFeedEvent, FeedApplyRefusal, MachineFeedState, MalformedPeerIdentity,
    PeerDirectoryState, PeerIdentity, PeerIdentityAlgorithm, PeerIdentityNotCurrent,
    PeerIdentityRecord,
};
pub use stage_piece_plan::StagePiecePlan;
pub use stage_upload_machine::{StageCancelOutcome, StagePhase, StageRefusal, StageUploadMachine};

pub use connection_machine::{
    ConnectionEvent, ConnectionMachine, ConnectionState, DataAdmission, RefusedConnectionEvent,
};
pub use follow_machine::{
    Coverage, FollowEffect, FollowMachine, FollowState, FollowTerminal, WitnessAnswer,
    WitnessVerdict,
};
pub use link_instant::LinkInstant;
pub use offer_machine::{LaneKind, OfferMachine, OfferWrite, TurnPlan};
pub use page_effects::{AskClass, PageAskRefusal, PageEffect, StartRefusal, StreamRef};
pub use page_table::{
    PAGE_ROOM_BYTES, PAGE_ROOM_LIMIT_BYTES, PageKind, PageOutcome, PageState, PageTable,
};
