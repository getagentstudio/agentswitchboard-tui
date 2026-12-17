#![expect(
    clippy::panic,
    clippy::unwrap_used,
    reason = "QUIC fixture setup and unexpected wire observations fail at the test site"
)]

mod remote_admission;
mod response_integrity;
mod stream_lifetime;
