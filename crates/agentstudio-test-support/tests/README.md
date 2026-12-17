# agentstudio-test-support test ownership

The crate has no integration or e2e target. `ReachTracker`'s unit and Hegel
property tests live beside it in `src/reach_tracker_test.rs`: the receipt
matches any marked history, duplicate declarations and undeclared marks are
refused.
