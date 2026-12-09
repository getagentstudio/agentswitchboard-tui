use hegel::generators as gs;

use super::{DEFAULT_CAMPAIGN_SEED, MalformedSeed, seed_from};

#[test]
fn an_unset_or_empty_seed_runs_the_default() {
    assert_eq!(seed_from(None), Ok(DEFAULT_CAMPAIGN_SEED));
    assert_eq!(seed_from(Some("")), Ok(DEFAULT_CAMPAIGN_SEED));
    assert_eq!(seed_from(Some("  ")), Ok(DEFAULT_CAMPAIGN_SEED));
}

/// Any u64 written in decimal, with surrounding blanks, is that seed.
#[hegel::test(test_cases = 200)]
fn a_written_seed_is_the_seed_run(case: hegel::TestCase) {
    let seed: u64 = case.draw(gs::integers::<u64>());
    let padding = " ".repeat(case.draw(gs::integers::<usize>().max_value(3)));
    assert_eq!(
        seed_from(Some(&format!("{padding}{seed}{padding}"))),
        Ok(seed)
    );
}

/// Text that is not a u64 is refused and named, never replaced by a seed.
#[test]
fn a_malformed_seed_is_refused_with_its_text() {
    for text in ["none", "-1", "18446744073709551616", "0x10", "1.5"] {
        assert_eq!(
            seed_from(Some(text)),
            Err(MalformedSeed {
                value: text.to_owned()
            }),
            "{text}"
        );
    }
}
