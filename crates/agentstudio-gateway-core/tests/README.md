# Portable gateway tests

The integration target exercises typed calls and raw dispatch on the same service,
including cancellation, observation capacity, byte limits and fixed-phase heartbeats.
A scripted transport supplies raw upgrades to the real Person-Link client. A manual
clock and recording dialer drive the reconnect loop. The desktop crate owns real
WebSocket, QUIC and Unix socket tests. Sibling unit tests include the Hegel campaigns.

`gateway_scope_test` covers a scope over several machines. `link_session_addresses_hegel_test`
checks complete and partial lists from several machines against a model: one machine's list
never moves another machine's session of the same id.

Run with `cargo gc nextest run -p agentstudio-gateway-core --locked`.
