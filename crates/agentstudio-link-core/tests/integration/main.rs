//! V5: the four machines M3 builds hold their promises under any order of
//! events, and no command is accepted. Generated event sequences drive the
//! real machines; an independent oracle, written from the rules (R9–R19,
//! R30, A29) rather than from the machines' code, is compared after every
//! step. No socket, screen or configuration is involved.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod v5_follow;
mod v5_gateway_pages;
mod v5_offer;
mod v5_pinned_wrong_builds;
