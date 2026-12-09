//! The four M3 link state machines, as pure code with the clock passed in
//! (M5, M6, M7, M8): connection, follow, page and offer. Events in,
//! decisions out; no socket, no wall clock, no Tokio. The fifth machine, for
//! commands, is specified in M3 and built in M4: here a command stream is
//! refused without changing any machine (R17).
//!
//! There is no credit or allowance ledger anywhere in this crate (D4, R19).

pub mod clock;
pub mod connection;
pub mod ended_ids;
pub mod follow;
pub mod offer;
pub mod page;

pub use clock::LinkInstant;
pub use connection::{
    ConnectionEvent, ConnectionMachine, ConnectionState, DataAdmission, RefusedConnectionEvent,
};
pub use follow::{
    Coverage, FollowEffect, FollowMachine, FollowState, FollowTerminal, WitnessAnswer,
    WitnessVerdict,
};
pub use offer::{LaneKind, OfferMachine, OfferWrite, TurnPlan};
pub use page::{
    AskClass, PAGE_ROOM_BYTES, PAGE_ROOM_LIMIT_BYTES, PageAskRefusal, PageEffect, PageKind,
    PageOutcome, PageState, PageTable, StartRefusal, StreamRef,
};
