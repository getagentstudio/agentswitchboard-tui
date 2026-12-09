# agentstudio-gateway tests

```sh
cargo gc nextest run -p agentstudio-gateway
```

`integration/main.rs` is the one integration target. It drives the crate's public API only:

- `page_routes` — the page and search routes over a real Unix socket through `GatewayServer`:
  whole-message paging under one pin, the 384 KiB single item and the oversized group, scope and
  message-limit refusals, the 600-deep search-open limit, a reader going away cancelling its held
  source read, a search waiting for a shared read slot, unloaded live changes reaching the older
  page that carries them, dirty ranges starting again, and the copy dropped when the attachment
  closes. Held reads run on a `ManualClock`; tests wait on the clock's held reads and the
  Gateway's counters, never on elapsed time.

Unit tests, including the Hegel campaigns, stay colocated with their implementations in
`src/**/*_test.rs`.
