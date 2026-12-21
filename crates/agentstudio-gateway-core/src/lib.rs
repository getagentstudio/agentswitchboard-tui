//! Portable gateway domain and platform ports.
pub mod approvals;
#[cfg(test)]
#[path = "manual_clock_test.rs"]
mod manual_clock_test;
pub mod ports;
pub mod remote;
pub mod service;
pub mod session;
