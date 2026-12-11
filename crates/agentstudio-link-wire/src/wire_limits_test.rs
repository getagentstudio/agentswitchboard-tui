use super::*;

#[test]
fn layered_frame_limits_are_the_exact_page_values() {
    assert_eq!(MAX_ITEM_BYTES, 393_216);
    assert_eq!(MAX_ROUTER_FRAME_BYTES, 524_288);
    assert_eq!(MAX_ENVELOPE_BYTES, 4_096);
    assert_eq!(MAX_LINK_BODY_BYTES, 528_384);
    assert_eq!(LENGTH_PREFIX_BYTES, 4);
}

#[test]
fn the_control_reserve_follows_from_the_fixed_windows() {
    // A21: W/2 - P, with P = three unread page streams plus the closing follow.
    let unread_page_and_follow_streams = (PAGE_READING_SLOTS + 1) as u64 * STREAM_WINDOW_BYTES;
    let reserve = CONNECTION_WINDOW_BYTES / 2 - unread_page_and_follow_streams;
    assert!(reserve >= CONTROL_RESERVE_FLOOR_BYTES, "reserve {reserve}");
}

#[test]
fn command_limits_are_the_design_values() {
    assert_eq!(COMMAND_CALL_LIMIT, Duration::from_secs(10), "A17");
    assert_eq!(COMMAND_INLINE_MAX_BYTES, 393_216, "A19: 384 KiB");
    assert_eq!(STAGE_PIECE_MAX_BYTES, 16_384, "R50, D18: 16 KiB");
    assert_eq!(STAGE_EXPIRY_LIMIT, Duration::from_secs(300), "A36");
    assert_eq!(COMMAND_QUEUE_MAX_ENTRIES, 32, "A18");
    assert_eq!(COMMAND_QUEUE_MAX_BYTES, 4_194_304, "A18: 4 MiB");
}

#[test]
fn tracked_memory_limits_match_a6() {
    assert_eq!(GATEWAY_TRACKED_MEMORY_BYTES, 3 * 1024 * 1024);
    assert_eq!(DAEMON_TRACKED_MEMORY_BYTES, 4_718_592);
}
