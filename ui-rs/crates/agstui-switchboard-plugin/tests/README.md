# Native plugin tests

Run `mbx nextest run --manifest-path ui-rs/Cargo.toml --workspace --locked --no-capture` from the repository root with the UI target and cache configured.

Sibling tests exercise scoped setup, dialog input, action eligibility, session navigation, search generations and scroll histories. The Hegel campaign compares each visible page with an independently split document and counts the reached operations.

The integration target invokes the registered key layers, commands, views and slot. A small ABI host records dialog and composer effects. The real desktop transport, store, driving core and projection run against an in-memory gateway with an injected clock. The test consumer translates plugin actions into transport calls, including a retry after an unavailable decision and a fresh read after the observation ends.

The desktop application must bind the plugin during setup, deliver actions on its executor and notify the handle when state changes. After an around jump the projection can have a newer edge even when the store has no reverse cursor. Invalidate the cached read before calling `message_latest` so the store fetches a fresh page.

The normal dependency graph excludes the desktop TLS stack. These tests inspect ABI nodes and gateway effects. They do not launch a terminal or a live gateway.
