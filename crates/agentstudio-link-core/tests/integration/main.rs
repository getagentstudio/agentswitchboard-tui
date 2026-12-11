//! V5: the four machines M3 builds hold their promises under any order of
//! events, and no command is accepted. Generated event sequences drive the
//! real machines; an independent oracle, written from the rules (R9–R19,
//! R30, A29) rather than from the machines' code, is compared after every
//! step. No socket, screen or configuration is involved.
//!
//! V16 (pure machines, gw/DEL-05): the M4 command and stage machines, the
//! same way, against a scripted Router and an oracle from R42–R50.

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "fixtures and harness helpers fail at the test site; clippy.toml relaxes these only inside #[test] bodies"
)]

mod v16_command_oracle;
mod v16_commands;
mod v16_router_world;
mod v5_follow;
mod v5_gateway_pages;
mod v5_offer;
mod v5_page_model;
mod v5_page_steps;
mod v5_pinned_wrong_builds;
