//! Pinned page-reader cases. The generated room and finish campaigns over
//! the whole contract domain live in `page_stream_campaign_test.rs`.

use super::*;
use crate::read_endings::RouterReply;
use crate::wire_frame_encoder::encode_link_frame;
use crate::wire_limits::LENGTH_PREFIX_BYTES;
use crate::wire_messages::{LinkFrame, WireVersion};

fn encoded(message: LinkMessage) -> Vec<u8> {
    encoded_on(1, message)
}

fn encoded_on(connection: u64, message: LinkMessage) -> Vec<u8> {
    encode_link_frame(&LinkFrame {
        version: WireVersion(1),
        connection: ConnectionNumber(connection),
        message,
    })
    .unwrap()
}

fn item(fill: u8, len: usize) -> RouterFrame {
    RouterFrame::new(vec![fill; len]).unwrap()
}

fn whole(item_count: u32) -> PageEnd {
    PageEnd::Whole {
        as_of: 42,
        item_count,
    }
}

fn page_bytes(items: &[RouterFrame], end: PageEnd) -> Vec<u8> {
    let mut bytes: Vec<u8> = items
        .iter()
        .flat_map(|item| encoded(LinkMessage::PageItem(item.clone())))
        .collect();
    bytes.extend(encoded(LinkMessage::PageEnd(end)));
    bytes
}

#[test]
fn an_ending_frame_then_a_clean_finish_is_a_checked_page() {
    let items = vec![item(1, 10), item(2, 20)];
    let mut reader = PageStreamReader::new(ConnectionNumber(1));
    reader.on_bytes(&page_bytes(&items, whole(2))).unwrap();
    assert_eq!(
        reader.on_fin().unwrap(),
        CheckedPage {
            items,
            end: whole(2)
        }
    );
}

fn answered(item_count: u32, reply_len: usize) -> PageEnd {
    PageEnd::Answered {
        item_count,
        reply: Box::new(RouterReply::new(vec![b'r'; reply_len]).unwrap()),
    }
}

#[test]
fn a_router_calls_reply_ends_the_page_after_its_items_and_takes_its_room() {
    // Arrange: two items, then the answered ending carrying the reply.
    let items = vec![item(1, 10), item(2, 20)];
    let mut reader = PageStreamReader::new(ConnectionNumber(1));

    // Act
    reader
        .on_bytes(&page_bytes(&items, answered(2, 30)))
        .unwrap();
    let page = reader.on_fin().unwrap();

    // Assert: the items as sent, the reply in the ending, and the reply
    // charged against the page's room like an item.
    assert_eq!(page.items, items);
    assert_eq!(page.end, answered(2, 30));
    assert_eq!(page.storage_bytes(), 60 + 3 * PAGE_ITEM_SLOT_BYTES);
}

#[test]
fn an_answered_ending_must_match_its_items_and_fit_the_room() {
    let mut short = PageStreamReader::new(ConnectionNumber(1));
    short
        .on_bytes(&page_bytes(&[item(1, 10)], answered(2, 30)))
        .unwrap();
    let too_big_items = vec![item(1, PAGE_ROOM_BYTES - 64 * 1024)];
    let past_room = PageStreamReader::new(ConnectionNumber(1))
        .on_bytes(&page_bytes(&too_big_items, answered(1, 128 * 1024)));

    assert_eq!(
        short.on_fin().unwrap_err(),
        FramingError::ItemCountMismatch {
            declared: 2,
            received: 1
        }
    );
    assert!(matches!(past_room, Err(FramingError::OverPageRoom { .. })));
}

#[test]
fn bytes_after_the_ending_frame_fail_the_page() {
    let mut reader = PageStreamReader::new(ConnectionNumber(1));
    reader
        .on_bytes(&page_bytes(&[item(1, 10)], whole(1)))
        .unwrap();
    assert_eq!(
        reader.on_bytes(&[0]).unwrap_err(),
        FramingError::TrailingBytesAfterEnding
    );
    // A whole extra frame after the ending, in the same read, fails too.
    let mut bytes = page_bytes(&[item(1, 10)], whole(1));
    bytes.extend(encoded(LinkMessage::PageItem(item(3, 3))));
    assert_eq!(
        PageStreamReader::new(ConnectionNumber(1))
            .on_bytes(&bytes)
            .unwrap_err(),
        FramingError::TrailingBytesAfterEnding
    );
}

#[test]
fn an_ending_with_no_clean_finish_is_missing_fin_and_hands_nothing_on() {
    let mut reader = PageStreamReader::new(ConnectionNumber(1));
    reader
        .on_bytes(&page_bytes(&[item(1, 10)], whole(1)))
        .unwrap();
    assert_eq!(reader.on_reset(), FramingError::MissingFin);
}

#[test]
fn a_finish_with_no_ending_frame_is_missing_ending() {
    let mut reader = PageStreamReader::new(ConnectionNumber(1));
    reader
        .on_bytes(&encoded(LinkMessage::PageItem(item(1, 10))))
        .unwrap();
    assert_eq!(reader.on_fin().unwrap_err(), FramingError::MissingEnding);
}

#[test]
fn a_whole_ending_after_a_missing_item_is_refused_at_the_finish() {
    // Two items declared; the first complete item frame never arrived, the
    // second and a valid ending did, then a clean finish.
    let mut bytes = encoded(LinkMessage::PageItem(item(2, 20)));
    bytes.extend(encoded(LinkMessage::PageEnd(whole(2))));
    let mut reader = PageStreamReader::new(ConnectionNumber(1));
    reader.on_bytes(&bytes).unwrap();
    assert_eq!(
        reader.on_fin().unwrap_err(),
        FramingError::ItemCountMismatch {
            declared: 2,
            received: 1
        }
    );
}

#[test]
fn frames_naming_another_connection_are_dropped_before_they_add_to_the_page() {
    let mut reader = PageStreamReader::new(ConnectionNumber(2));
    let mut bytes = encoded_on(1, LinkMessage::PageItem(item(9, 30)));
    bytes.extend(encoded_on(2, LinkMessage::PageItem(item(1, 10))));
    bytes.extend(encoded_on(1, LinkMessage::PageEnd(whole(2))));
    reader.on_bytes(&bytes).unwrap();
    assert_eq!(reader.take_stale_frames_dropped(), 2);
    assert_eq!(reader.take_stale_frames_dropped(), 0, "counted once");
    // The old connection's ending did not end the page.
    assert_eq!(reader.on_fin().unwrap_err(), FramingError::MissingEnding);

    let mut reader = PageStreamReader::new(ConnectionNumber(2));
    let mut bytes = encoded_on(1, LinkMessage::PageItem(item(9, 30)));
    bytes.extend(encoded_on(2, LinkMessage::PageItem(item(1, 10))));
    bytes.extend(encoded_on(2, LinkMessage::PageEnd(whole(1))));
    reader.on_bytes(&bytes).unwrap();
    assert_eq!(
        reader.on_fin().unwrap(),
        CheckedPage {
            items: vec![item(1, 10)],
            end: whole(1)
        },
        "only the current connection's item is in the page"
    );
}

#[test]
fn a_stale_frame_larger_than_the_room_left_is_dropped_and_the_page_still_checks() {
    // The page holds one 300,000 B item of its own; about 228 KB of room
    // are left. An individually legal 300,000 B item naming an older connection
    // arrives: it is dropped by its tag, never set aside, and never fails
    // the page. The page's own ending and clean finish then check it.
    let own = item(1, 300_000);
    let mut bytes = encoded_on(2, LinkMessage::PageItem(own.clone()));
    bytes.extend(encoded_on(1, LinkMessage::PageItem(item(9, 300_000))));
    bytes.extend(encoded_on(2, LinkMessage::PageEnd(whole(1))));
    let mut reader = PageStreamReader::new(ConnectionNumber(2));
    for chunk in bytes.chunks(16 * 1024) {
        reader.on_bytes(chunk).unwrap();
        assert!(
            reader.tracked_bytes() <= PAGE_ROOM_BYTES + LENGTH_PREFIX_BYTES,
            "the stale frame is never set aside: {}",
            reader.tracked_bytes()
        );
    }
    assert_eq!(reader.take_stale_frames_dropped(), 1);
    assert_eq!(
        reader.on_fin().unwrap(),
        CheckedPage {
            items: vec![own],
            end: whole(1)
        }
    );
}

#[test]
fn a_frame_that_would_pass_the_page_room_fails_before_it_is_set_aside() {
    let first = item(1, 300_000);
    let second = item(2, 300_000);
    let mut bytes = encoded(LinkMessage::PageItem(first));
    let second_frame = encoded(LinkMessage::PageItem(second));
    let declared = second_frame.len() - LENGTH_PREFIX_BYTES;
    bytes.extend(second_frame);
    let mut reader = PageStreamReader::new(ConnectionNumber(1));
    assert_eq!(
        reader.on_bytes(&bytes).unwrap_err(),
        FramingError::OverPageRoom {
            declared,
            // The first item's bytes and its slot are taken.
            room: PAGE_ROOM_BYTES - 300_000 - PAGE_ITEM_SLOT_BYTES
        }
    );
    assert!(
        reader.tracked_bytes() <= PAGE_ROOM_BYTES,
        "nothing was set aside for the frame that did not fit: {}",
        reader.tracked_bytes()
    );
}

/// Empty items, each a legal frame with no bytes to hold, still take a slot
/// of the page's room: a page of them is refused once its room is used,
/// and the item list never holds more than the room pays for.
#[test]
fn empty_items_take_room_and_a_page_of_them_is_refused_within_its_room() {
    let empty = encoded(LinkMessage::PageItem(item(0, 0)));
    let mut reader = PageStreamReader::new(ConnectionNumber(1));
    let mut refused = None;
    // More empty items than the room holds slots for, without a bound in
    // the reader the loop runs to its end.
    for sent in 0..PAGE_ROOM_BYTES {
        match reader.on_bytes(&empty) {
            Ok(()) => assert!(
                reader.tracked_bytes() <= PAGE_ROOM_BYTES + LENGTH_PREFIX_BYTES,
                "{} B tracked after {sent} empty items",
                reader.tracked_bytes()
            ),
            Err(error) => {
                refused = Some((sent, error));
                break;
            }
        }
    }
    let (taken, error) = refused.expect("a page of empty items is refused at its room");
    assert!(
        matches!(error, FramingError::OverPageRoom { .. }),
        "{error:?}"
    );
    assert_eq!(reader.items.len(), taken);
    assert!(taken <= PAGE_ROOM_BYTES / PAGE_ITEM_SLOT_BYTES);
    assert!(
        reader.items.capacity() * std::mem::size_of::<RouterFrame>() <= PAGE_ROOM_BYTES,
        "the item list itself stays within the room: capacity {}",
        reader.items.capacity()
    );
    println!(
        "refused after {taken} empty items; list capacity {}",
        reader.items.capacity()
    );
}
