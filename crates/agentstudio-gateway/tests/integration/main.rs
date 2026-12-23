#![cfg_attr(
    feature = "fixture-gateway",
    expect(
        clippy::indexing_slicing,
        clippy::panic,
        clippy::unwrap_used,
        reason = "socket setup and unexpected wire observations (a missing JSON field) fail at the test site"
    )
)]

#[cfg(feature = "fixture-gateway")]
mod driving_routes;
#[cfg(feature = "fixture-gateway")]
mod page_routes;
mod peer_refusal;
#[cfg(target_os = "macos")]
mod sealed_info_plist;

#[cfg(feature = "fixture-broker")]
mod broker_sockets;
