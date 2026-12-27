//! Test-only helpers shared by the workspace's Tier 2 (Hegel) and Tier 3
//! (Turmoil) suites. Crates take this package as a dev-dependency only; the
//! `workspace-architecture-check` test-support policy rejects any other edge.

mod campaign_seed;
mod manual_link_clock;
mod reach_tracker;
pub mod tool_request_cases;

pub use campaign_seed::{DEFAULT_CAMPAIGN_SEED, MalformedSeed, campaign_settings, seed_from};
pub use manual_link_clock::ManualLinkClock;
pub use reach_tracker::ReachTracker;
