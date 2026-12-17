//! Required observations in a test history, recorded after their assertions pass.
//!
//! A Hegel state-machine or property campaign names the branches it must
//! reach, marks each one after the step's assertions pass, and ends with
//! `assert_all_reached`. A campaign that never reached a branch fails instead of
//! passing vacuously. Ported from codex-router's
//! `central-engine-test-support/src/reach.rs`.
use std::collections::BTreeMap;

/// `Debug` prints every label's count: the campaign's reachability receipt.
#[derive(Debug)]
pub struct ReachTracker {
    counts: BTreeMap<&'static str, usize>,
}

impl ReachTracker {
    /// Track `required` labels, each starting at zero. Duplicate labels are a
    /// misconfigured test and panic.
    #[must_use]
    pub fn new(required: &[&'static str]) -> Self {
        let counts: BTreeMap<_, _> = required.iter().map(|&label| (label, 0)).collect();
        assert_eq!(counts.len(), required.len(), "duplicate reach label");
        Self { counts }
    }

    /// Count one observation of `label`. An unknown label panics.
    #[expect(clippy::panic, reason = "an unknown label is a misconfigured test")]
    pub fn mark(&mut self, label: &'static str) {
        let count = self
            .counts
            .get_mut(label)
            .unwrap_or_else(|| panic!("unknown reach label: {label}"));
        *count += 1;
    }

    /// Panic, naming every unreached label and all counts, unless each
    /// required label was marked at least once.
    pub fn assert_all_reached(&self) {
        let unreached: Vec<_> = self
            .counts
            .iter()
            .filter_map(|(&label, &count)| (count == 0).then_some(label))
            .collect();
        assert!(
            unreached.is_empty(),
            "unreached labels ({}/{}): {unreached:?}; reach counts: {:?}",
            unreached.len(),
            self.counts.len(),
            self.counts
        );
    }
}

#[cfg(test)]
#[path = "reach_tracker_test.rs"]
mod tests;
