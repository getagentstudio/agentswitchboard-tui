//! Runs one Hegel campaign under each recorded seed and fails unless that seed's campaign reached
//! every required branch. Each seed prints its reach counts: the campaign's receipt.
//!
//! `CAMPAIGN_SEED=<u64>` replays one seed instead of the recorded set.

use agentstudio_test_support::ReachTracker;

/// The recorded seeds every campaign runs under; a failure names the seed to replay.
pub(crate) const CAMPAIGN_SEEDS: [u64; 3] = [0x5eed_0001, 0x5eed_0702, 0x5eed_2026];

fn campaign_seeds() -> Vec<u64> {
    match std::env::var("CAMPAIGN_SEED") {
        Ok(seed) => vec![
            seed.parse()
                .unwrap_or_else(|_| panic!("CAMPAIGN_SEED must be a u64, got {seed:?}")),
        ],
        Err(_) => CAMPAIGN_SEEDS.to_vec(),
    }
}

/// Run `case_fn` for `test_cases` generated cases under every seed. Each seed gets a fresh
/// tracker over `required`; `case_fn` marks a label only after that case's assertions passed.
pub(crate) fn run_seeded_campaign(
    name: &str,
    required: &[&'static str],
    test_cases: u64,
    mut case_fn: impl FnMut(&hegel::TestCase, &mut ReachTracker),
) {
    for seed in campaign_seeds() {
        let mut reach = ReachTracker::new(required);
        hegel::Hegel::new(|case| case_fn(&case, &mut reach))
            .settings(
                hegel::Settings::new()
                    .test_cases(test_cases)
                    .seed(Some(seed)),
            )
            .run();
        eprintln!("{name} seed={seed} cases={test_cases} reach: {reach:?}");
        reach.assert_all_reached();
    }
}
