# Projection tests

Run `mbx nextest run -p agstui-projection --locked --success-output immediate` from the workspace root.

- Sibling unit tests in `src/` exercise the decoder, text safety, limits, publication barriers, live parts, eviction and teardown.
- The Hegel campaign in `src/window_history_test.rs` drives generated gateway histories and checks the retained slice after every transition. Replay with the printed `HEGEL_SEED`. Missing branch coverage fails the campaign.
- `integration/main.rs` exercises the public projection with gateway DTOs, walking 50 pages, a depth-600 search result and a live tail. A separate large-message walk isolates the byte cap. These are synthetic in-process journeys. They measure retained raw item bytes, not allocator RSS or desktop viewport behavior.

The Claude usage fixture contains only session usage items from recording events 160, 164, 165, 168 and 181, with synthetic item and turn IDs. It contains no paths, sender IDs or conversation text.
