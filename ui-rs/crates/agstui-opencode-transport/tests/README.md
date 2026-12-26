# Desktop transport tests

The integration target connects the Rust mux to a Unix socket pair. A test relay opens one loopback TCP connection per stream. The HTTP peer checks the MCP envelope, serves fixed and chunked responses, and holds an SSE stream open until the relay receives RESET. This tests the client protocol without launching the production launcher or gateway.

The paging tests use the same peer with the generated OpenCode client and the local store. The peer replaces the session pin on each fresh head and rejects older reads that skip the current boundary. One test checks every retained ID over 50 pages of 100 messages, observes the request count after each page, and checks both session switch and detach. Turn-end idle markers share the store's row budget, so the mixed transcript test checks the turn shape and that budget rather than a fixed message count. Another returns to the tail twice and checks the four reads needed to recover an overlapping prefix and the single read needed for the next page. The viewport covers the oldest 20 rows during older reads.

Sibling tests cover protocol rejection, response framing, multiplexed histories, route outcomes and the viewport calculation. Run from the repository root with `mbx nextest run --manifest-path ui-rs/Cargo.toml --workspace --locked --no-capture`.

Page requests have a sibling campaign, `src/page_history_hegel_test.rs`. It drives paging, `Home`, search hits, live changes, cancels, leaving and returning in any order through OpenCode's store, against a scripted gateway that retires pins. After each step the store shows an unbroken run of messages in their newest state. Replay one seed with `HEGEL_SEED=<seed>`.
