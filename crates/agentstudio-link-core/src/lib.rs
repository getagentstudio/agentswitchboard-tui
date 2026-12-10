//! The four M3 link state machines, as pure code with the clock passed in
//! (M5, M6, M7, M8): connection, follow, page and offer. Events in,
//! decisions out; no socket, no wall clock, no Tokio. The fifth machine, for
//! commands, is specified in M3 and built in M4: here a command stream is
//! refused without changing any machine (R17).
//!
//! There is no credit or allowance ledger anywhere in this crate (D4, R19).

pub mod connection_grant;
pub mod connection_machine;
pub mod ended_ids;
pub mod follow_machine;
pub mod link_instant;
pub mod offer_machine;
pub mod page_effects;
pub mod page_table;
pub mod peer_directory;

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
