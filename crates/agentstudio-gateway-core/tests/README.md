# Portable gateway tests

The integration target exercises typed calls and raw dispatch on the same service,
including cancellation, observation capacity, byte limits and fixed-phase heartbeats.
A scripted transport supplies raw upgrades to the real Person-Link client. A manual
clock and recording dialer drive the reconnect loop. The desktop crate owns real
WebSocket, QUIC and Unix socket tests. Sibling unit tests include the Hegel campaigns.

Run with `cargo gc nextest run -p agentstudio-gateway-core --locked`.
