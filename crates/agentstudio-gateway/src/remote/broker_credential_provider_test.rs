use super::*;
#[test]
fn bounds_the_broker_cooldown() {
    for (given, expected) in [(0, 1), (550, 550), (u64::MAX, 300_000)] {
        assert_eq!(
            refusal(Reason::RateLimited, Some(given)),
            Failure::RateLimited {
                retry_after_ms: expected
            }
        );
    }
}
