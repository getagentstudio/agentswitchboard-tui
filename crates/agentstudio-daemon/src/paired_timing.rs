//! The paired local-versus-link estimator behind the feels-local bar (R41, D19).
//!
//! Each sample is one action done twice, on this Mac and across the link, and
//! the time the link added is taken per pair before any quantile: the p90 and
//! p99 are of those per-pair added times, never the difference of two
//! quantiles. A pair that failed or ran past its timeout is kept and counts as
//! slower than any bar. Intervals come from a moving-block bootstrap so
//! neighbouring pairs that share conditions stay together, and the clock-skew
//! bound between the two clocks is added to every bar verdict.
//!
//! Scope: this is estimator proof only. It times nothing to the screen's
//! store, so it closes no part of R41's end-to-end bar across the compiled TUI.

use std::num::NonZeroUsize;

/// One paired measurement of the same action: on this Mac and across the link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairedSample {
    Completed {
        local_us: u64,
        remote_us: u64,
    },
    /// Either side failed or ran past its timeout. Never dropped.
    FailedOrTimedOut,
}

impl PairedSample {
    /// The time the link added to this pair; a link faster than this Mac adds
    /// nothing.
    pub fn added_time(self) -> AddedTime {
        match self {
            Self::Completed {
                local_us,
                remote_us,
            } => AddedTime::Micros(remote_us.saturating_sub(local_us)),
            Self::FailedOrTimedOut => AddedTime::FailedOrTimedOut,
        }
    }
}

/// The time the link added to one pair. The declared order makes a failed or
/// timed-out pair slower than every measured one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AddedTime {
    Micros(u64),
    FailedOrTimedOut,
}

impl AddedTime {
    /// True when this added time, widened by the clock-skew bound, is within
    /// `bar_us`. A failed pair is within no bar.
    pub fn within(self, bar_us: u64, clock_skew_bound_us: u64) -> bool {
        match self {
            Self::Micros(added) => added
                .checked_add(clock_skew_bound_us)
                .is_some_and(|widened| widened <= bar_us),
            Self::FailedOrTimedOut => false,
        }
    }
}

/// A quantile in thousandths: `P90` is 900.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quantile {
    per_mille: u16,
}

pub const P90: Quantile = Quantile { per_mille: 900 };
pub const P99: Quantile = Quantile { per_mille: 990 };

impl Quantile {
    /// A quantile of 1 to 1000 thousandths.
    pub fn per_mille(per_mille: u16) -> Option<Self> {
        (1..=1000)
            .contains(&per_mille)
            .then_some(Self { per_mille })
    }

    /// The nearest-rank index of this quantile in `len` sorted values.
    fn index_in(self, len: usize) -> Option<usize> {
        let scaled = len.checked_mul(usize::from(self.per_mille))?;
        let rank = scaled.div_ceil(1000).max(1);
        rank.checked_sub(1).filter(|index| *index < len)
    }

    /// The nearest-rank quantile of `sorted`, which must be sorted ascending.
    pub fn of_sorted<T: Copy>(self, sorted: &[T]) -> Option<T> {
        self.index_in(sorted.len())
            .and_then(|index| sorted.get(index).copied())
    }
}

/// How the moving-block bootstrap resamples, with its own seed so the same
/// samples always give the same interval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BootstrapPlan {
    /// Consecutive pairs drawn together.
    pub block_len: NonZeroUsize,
    pub resamples: NonZeroUsize,
    /// The interval's confidence in thousandths, such as 950.
    pub confidence: Quantile,
    pub seed: u64,
}

/// One quantile of the added time with its bootstrap interval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuantileEstimate {
    pub point: AddedTime,
    pub lower: AddedTime,
    pub upper: AddedTime,
}

/// The bar a condition is held to: the most time the link may add at the p90
/// and the p99.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimingBar {
    pub p90_added_us: u64,
    pub p99_added_us: u64,
}

/// What one condition's paired run reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PairedTimingReport {
    pub pairs: usize,
    pub failed_or_timed_out: usize,
    pub p90: QuantileEstimate,
    pub p99: QuantileEstimate,
    /// The most the two clocks may disagree by, as compared before the run.
    pub clock_skew_bound_us: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("a paired timing report needs at least one pair")]
pub struct NoPairs;

impl PairedTimingReport {
    /// Reports `samples`, in the order they were measured.
    pub fn from_samples(
        samples: &[PairedSample],
        clock_skew_bound_us: u64,
        plan: &BootstrapPlan,
    ) -> Result<Self, NoPairs> {
        let added: Vec<AddedTime> = samples.iter().map(|sample| sample.added_time()).collect();
        let p90 = estimate(&added, P90, plan).ok_or(NoPairs)?;
        let p99 = estimate(&added, P99, plan).ok_or(NoPairs)?;
        Ok(Self {
            pairs: samples.len(),
            failed_or_timed_out: added
                .iter()
                .filter(|time| **time == AddedTime::FailedOrTimedOut)
                .count(),
            p90,
            p99,
            clock_skew_bound_us,
        })
    }

    /// True when both point quantiles, widened by the clock-skew bound, are
    /// within the bar.
    pub fn meets(&self, bar: TimingBar) -> bool {
        self.p90
            .point
            .within(bar.p90_added_us, self.clock_skew_bound_us)
            && self
                .p99
                .point
                .within(bar.p99_added_us, self.clock_skew_bound_us)
    }
}

/// The quantile of `added` (in measurement order) with its interval.
fn estimate(
    added: &[AddedTime],
    quantile: Quantile,
    plan: &BootstrapPlan,
) -> Option<QuantileEstimate> {
    let mut sorted = added.to_vec();
    sorted.sort_unstable();
    let point = quantile.of_sorted(&sorted)?;
    let mut generator = SplitMix64::new(plan.seed);
    let mut resampled_quantiles = Vec::with_capacity(plan.resamples.get());
    for _ in 0..plan.resamples.get() {
        let mut resample = block_resample(added, plan.block_len, &mut generator);
        resample.sort_unstable();
        resampled_quantiles.push(quantile.of_sorted(&resample)?);
    }
    resampled_quantiles.sort_unstable();
    let tail = (1000 - plan.confidence.per_mille) / 2;
    let lower_quantile = Quantile::per_mille(tail.max(1))?;
    let upper_quantile = Quantile::per_mille(1000 - tail)?;
    Some(QuantileEstimate {
        point,
        lower: lower_quantile.of_sorted(&resampled_quantiles)?,
        upper: upper_quantile.of_sorted(&resampled_quantiles)?,
    })
}

/// One moving-block resample of `added`, the same length: blocks of
/// consecutive pairs from random starts, the last cut to fit.
fn block_resample(
    added: &[AddedTime],
    block_len: NonZeroUsize,
    generator: &mut SplitMix64,
) -> Vec<AddedTime> {
    let len = added.len();
    let block = block_len.get().min(len);
    let starts = len - block + 1;
    let mut resample = Vec::with_capacity(len);
    while resample.len() < len {
        let start = generator.below(starts);
        let wanted = block.min(len - resample.len());
        if let Some(run) = added.get(start..start + wanted) {
            resample.extend_from_slice(run);
        } else {
            break;
        }
    }
    resample
}

/// SplitMix64: a small, fixed generator, so a seed names one interval.
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = self.state;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        mixed ^ (mixed >> 31)
    }

    /// A value in `0..bound` (bound at least 1); the modulo bias is far below
    /// a bootstrap's own noise.
    fn below(&mut self, bound: usize) -> usize {
        let Ok(bound64) = u64::try_from(bound.max(1)) else {
            return 0;
        };
        usize::try_from(self.next() % bound64).unwrap_or(0)
    }
}

#[cfg(test)]
#[path = "paired_timing_test.rs"]
mod tests;
