#![expect(
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    reason = "socket setup and unexpected wire observations (a missing JSON field) fail at the test site"
)]

mod page_routes;
