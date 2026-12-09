//! Test-only helpers shared by the workspace's Tier 2 (Hegel) and Tier 3
//! (Turmoil) suites. Crates take this package as a dev-dependency only; the
//! `workspace-architecture-check` test-support policy rejects any other edge.

mod campaign_seed;
mod reach_tracker;

pub use campaign_seed::{DEFAULT_CAMPAIGN_SEED, MalformedSeed, campaign_settings, seed_from};
pub use reach_tracker::ReachTracker;
