//! The paired estimator against an independent model (R41, D19). The model
//! takes each pair's added time with plain arithmetic, keeps a failed pair as
//! `None` (slower than everything) and finds a nearest-rank quantile by
//! counting, not by indexing. Reach labels are marked only after the
//! assertions that establish them.

use std::num::NonZeroUsize;

use hegel::TestCase;
use hegel::generators as gs;

use super::*;
use agentstudio_test_support::{ReachTracker, campaign_settings};

fn plan(block_len: usize, resamples: usize, seed: u64) -> BootstrapPlan {
    BootstrapPlan {
        block_len: NonZeroUsize::new(block_len).unwrap(),
        resamples: NonZeroUsize::new(resamples).unwrap(),
        confidence: Quantile::per_mille(950).unwrap(),
        seed,
    }
}

fn completed(local_us: u64, remote_us: u64) -> PairedSample {
    PairedSample::Completed {
        local_us,
        remote_us,
    }
}

/// The model's added time: `None` is a failed or timed-out pair.
fn model_added(sample: PairedSample) -> Option<u64> {
    match sample {
        PairedSample::Completed {
            local_us,
            remote_us,
        } => Some(u64::try_from((i128::from(remote_us) - i128::from(local_us)).max(0)).unwrap()),
        PairedSample::FailedOrTimedOut => None,
    }
}

/// `None` sorts after every `Some`.
fn model_le(left: Option<u64>, right: Option<u64>) -> bool {
    match (left, right) {
        (_, None) => true,
        (None, Some(_)) => false,
        (Some(left), Some(right)) => left <= right,
    }
}

/// The smallest value `v` of `values` with at least `per_mille` thousandths of
/// the values at or below it.
fn model_quantile(values: &[Option<u64>], per_mille: usize) -> Option<u64> {
    let needed = values.len() * per_mille;
    values
        .iter()
        .copied()
        .filter(|candidate| {
            let at_or_below = values.iter().filter(|x| model_le(**x, *candidate)).count();
            at_or_below * 1000 >= needed
        })
        .reduce(|best, candidate| {
            if model_le(candidate, best) {
                candidate
            } else {
                best
            }
        })
        .flatten()
}

fn as_model(time: AddedTime) -> Option<u64> {
    match time {
        AddedTime::Micros(added) => Some(added),
        AddedTime::FailedOrTimedOut => None,
    }
}

#[test]
fn paired_differences_catch_what_a_difference_of_quantiles_hides() {
    // Arrange: the remote times are the local times shifted by one pair, so
    // both marginals are identical and their quantiles differ by nothing,
    // while nine of ten pairs added 100 µs.
    let local: Vec<u64> = (0..10).map(|index| index * 100).collect();
    let samples: Vec<PairedSample> = (0..10)
        .map(|index| completed(local[index], local[(index + 1) % 10]))
        .collect();
    let mut sorted_local = local.clone();
    sorted_local.sort_unstable();
    let mut sorted_remote: Vec<u64> = (0..10).map(|index| local[(index + 1) % 10]).collect();
    sorted_remote.sort_unstable();
    let marginal_gap =
        P90.of_sorted(&sorted_remote).unwrap() - P90.of_sorted(&sorted_local).unwrap();

    // Act
    let report = PairedTimingReport::from_samples(&samples, 0, &plan(2, 50, 7)).unwrap();

    // Assert: the difference of quantiles would pass a 50 µs bar; the paired
    // p90 does not.
    assert_eq!(marginal_gap, 0);
    assert_eq!(report.p90.point, AddedTime::Micros(100));
    assert!(!report.meets(TimingBar {
        p90_added_us: 50,
        p99_added_us: 1_000,
    }));
}

#[test]
fn failed_pairs_past_the_tail_miss_every_bar() {
    // Arrange: 2 of 10 pairs failed; every completed pair added nothing.
    let mut samples = vec![completed(5, 5); 8];
    samples.extend([PairedSample::FailedOrTimedOut; 2]);

    // Act
    let report = PairedTimingReport::from_samples(&samples, 0, &plan(1, 20, 1)).unwrap();

    // Assert
    assert_eq!(report.failed_or_timed_out, 2);
    assert_eq!(report.p90.point, AddedTime::FailedOrTimedOut);
    assert!(!report.meets(TimingBar {
        p90_added_us: u64::MAX,
        p99_added_us: u64::MAX,
    }));
}

#[test]
fn no_pairs_is_no_report() {
    assert_eq!(
        PairedTimingReport::from_samples(&[], 0, &plan(1, 1, 0)),
        Err(NoPairs)
    );
}

const TIMING_REACH: &[&str] = &[
    "a quantile landed on a failed pair",
    "every pair completed",
    "a pair where the link was faster than this Mac",
    "the bar met",
    "the bar missed only because of the clock-skew bound",
    "a block longer than the samples",
    "a single pair",
    "paired p90 differs from the difference of marginal p90s",
];

#[test]
fn reports_match_the_model_for_any_samples() {
    let mut reach = ReachTracker::new(TIMING_REACH);
    hegel::Hegel::new(|tc| report_matches_model(&tc, &mut reach))
        .settings(campaign_settings("paired timing", 400))
        .run();
    reach.assert_all_reached();
}

fn drawn_samples(tc: &TestCase) -> Vec<PairedSample> {
    let len = tc.draw(gs::integers::<usize>().min_value(1).max_value(40));
    let failure_weight = if tc.draw(gs::weighted_booleans(0.3)) {
        0.0
    } else {
        0.15
    };
    (0..len)
        .map(|_| {
            if tc.draw(gs::weighted_booleans(failure_weight)) {
                PairedSample::FailedOrTimedOut
            } else {
                let local_us = tc.draw(gs::integers::<u64>().max_value(20_000));
                let remote_us = tc.draw(gs::integers::<u64>().max_value(40_000));
                completed(local_us, remote_us)
            }
        })
        .collect()
}

fn report_matches_model(tc: &TestCase, reach: &mut ReachTracker) {
    let samples = drawn_samples(tc);
    let block_len = tc.draw(gs::integers::<usize>().min_value(1).max_value(50));
    let seed = tc.draw(gs::integers::<u64>());
    let skew = tc.draw(gs::integers::<u64>().max_value(2_000));
    let bar = TimingBar {
        p90_added_us: tc.draw(gs::integers::<u64>().max_value(40_000)),
        p99_added_us: tc.draw(gs::integers::<u64>().max_value(40_000)),
    };
    let plan = plan(block_len, 30, seed);

    let report = PairedTimingReport::from_samples(&samples, skew, &plan).unwrap();

    // The points are the model's quantiles of the per-pair added times.
    let added: Vec<Option<u64>> = samples.iter().copied().map(model_added).collect();
    let model_p90 = model_quantile(&added, 900);
    let model_p99 = model_quantile(&added, 990);
    assert_eq!(as_model(report.p90.point), model_p90);
    assert_eq!(as_model(report.p99.point), model_p99);
    assert_eq!(report.pairs, samples.len());
    assert_eq!(
        report.failed_or_timed_out,
        added.iter().filter(|time| time.is_none()).count()
    );
    // Every interval is ordered and inside the data.
    let smallest = added
        .iter()
        .copied()
        .reduce(|a, b| if model_le(a, b) { a } else { b })
        .flatten();
    for estimate in [report.p90, report.p99] {
        assert!(estimate.lower <= estimate.upper);
        let lower = as_model(estimate.lower);
        assert!(smallest.is_none_or(|smallest| lower.is_none_or(|lower| smallest <= lower)));
        assert!(added.iter().any(|value| *value == as_model(estimate.upper)));
    }
    // The bar verdict is the model's, with the skew added.
    let within = |model: Option<u64>, limit: u64| {
        model.is_some_and(|value| {
            value
                .checked_add(skew)
                .is_some_and(|widened| widened <= limit)
        })
    };
    let model_meets = within(model_p90, bar.p90_added_us) && within(model_p99, bar.p99_added_us);
    assert_eq!(report.meets(bar), model_meets);
    // The same seed gives the same interval.
    assert_eq!(
        PairedTimingReport::from_samples(&samples, skew, &plan).unwrap(),
        report
    );

    if model_p90.is_none() || model_p99.is_none() {
        reach.mark("a quantile landed on a failed pair");
    }
    if added.iter().all(Option::is_some) {
        reach.mark("every pair completed");
    }
    if samples.iter().any(|sample| {
        matches!(sample, PairedSample::Completed { local_us, remote_us } if remote_us < local_us)
    }) {
        reach.mark("a pair where the link was faster than this Mac");
    }
    if model_meets {
        reach.mark("the bar met");
    }
    let unskewed = PairedTimingReport {
        clock_skew_bound_us: 0,
        ..report
    };
    if !model_meets && unskewed.meets(bar) {
        reach.mark("the bar missed only because of the clock-skew bound");
    }
    if block_len > samples.len() {
        reach.mark("a block longer than the samples");
    }
    if samples.len() == 1 {
        assert_eq!(report.p90.lower, report.p90.upper);
        reach.mark("a single pair");
    }
    let marginal = |pick: fn(&PairedSample) -> Option<u64>| {
        let values: Vec<Option<u64>> = samples.iter().map(pick).collect();
        model_quantile(&values, 900)
    };
    let local_p90 = marginal(|sample| match sample {
        PairedSample::Completed { local_us, .. } => Some(*local_us),
        PairedSample::FailedOrTimedOut => None,
    });
    let remote_p90 = marginal(|sample| match sample {
        PairedSample::Completed { remote_us, .. } => Some(*remote_us),
        PairedSample::FailedOrTimedOut => None,
    });
    if let (Some(local), Some(remote), Some(paired)) = (local_p90, remote_p90, model_p90)
        && remote.saturating_sub(local) != paired
    {
        reach.mark("paired p90 differs from the difference of marginal p90s");
    }
}
