The binary's sibling `src/byte_relay_test.rs` runs both fixtures under nextest
so the relay stays private. It includes `byte_relay_hegel.rs` only in the test
module and re-executes the signed Rust test binary on an inherited socketpair.
The client sends late frames for a released stream, reads another page while
SSE is open, and finishes with a deliberately invalid future ID.
