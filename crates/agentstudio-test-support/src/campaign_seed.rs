//! A reproducible seed for every Hegel campaign.
//!
//! A campaign runs from `HEGEL_SEED` when it is set (the variable Hegel
//! itself reads), and otherwise from `DEFAULT_CAMPAIGN_SEED`, so a plain run
//! is the same run every time. `campaign_settings` prints the seed before the
//! campaign starts: a failure replays exactly with `HEGEL_SEED=<seed>`, and a
//! multi-seed receipt is the same test run once per seed.

/// The seed a campaign uses when `HEGEL_SEED` is not set.
pub const DEFAULT_CAMPAIGN_SEED: u64 = 0x5EED_0003;

/// Why `HEGEL_SEED` could not name a seed.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("HEGEL_SEED={value:?} is not a u64 seed")]
pub struct MalformedSeed {
    value: String,
}

/// The seed named by a `HEGEL_SEED` value, or the default when it is unset
/// or empty.
pub fn seed_from(value: Option<&str>) -> Result<u64, MalformedSeed> {
    match value.map(str::trim) {
        None | Some("") => Ok(DEFAULT_CAMPAIGN_SEED),
        Some(text) => text.parse().map_err(|_| MalformedSeed {
            value: text.to_owned(),
        }),
    }
}

/// Settings for a campaign of `test_cases` cases with its seed fixed and
/// printed. A malformed `HEGEL_SEED` fails the test rather than running
/// some other seed.
#[expect(
    clippy::panic,
    reason = "a malformed HEGEL_SEED is a misconfigured run and must stop it"
)]
pub fn campaign_settings(campaign: &str, test_cases: u64) -> hegel::Settings {
    let value = std::env::var("HEGEL_SEED").ok();
    let seed = seed_from(value.as_deref()).unwrap_or_else(|error| panic!("{error}"));
    println!(
        "{campaign}: hegel seed={seed} test_cases={test_cases} (replay with HEGEL_SEED={seed})"
    );
    hegel::Settings::new()
        .test_cases(test_cases)
        .seed(Some(seed))
}

#[cfg(test)]
#[path = "campaign_seed_test.rs"]
mod tests;
