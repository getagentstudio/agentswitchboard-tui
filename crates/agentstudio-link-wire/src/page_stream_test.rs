use hegel::TestCase;
use hegel::generators as gs;

use super::*;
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

/// Whatever item sizes arrive, in whatever parts, the reader never holds
/// more than the page's room plus one length prefix; the page checks only
/// when every frame fitted the room left when it began.
#[hegel::test(test_cases = 100)]
fn a_page_never_holds_more_than_its_room(tc: TestCase) {
    let sizes = tc.draw(gs::vecs(gs::integers::<usize>().max_value(200_000)).max_size(6));
    let items: Vec<RouterFrame> = (0u8..)
        .zip(&sizes)
        .map(|(index, size)| item(index, *size))
        .collect();
    let end = whole(u32::try_from(items.len()).unwrap());
    // Each frame must fit what the items held leave, and each item with its
    // slot must fit too; each item held takes its bytes and a slot.
    let mut fits = true;
    let mut held = 0;
    for item in &items {
        let body = encoded(LinkMessage::PageItem(item.clone())).len() - LENGTH_PREFIX_BYTES;
        if held + body > PAGE_ROOM_BYTES
            || held + item.len() + PAGE_ITEM_SLOT_BYTES > PAGE_ROOM_BYTES
        {
            fits = false;
            break;
        }
        held += item.len() + PAGE_ITEM_SLOT_BYTES;
    }
    let end_body = encoded(LinkMessage::PageEnd(end.clone())).len() - LENGTH_PREFIX_BYTES;
    fits &= held + end_body <= PAGE_ROOM_BYTES;
    let bytes = page_bytes(&items, end.clone());
    let cuts = tc.draw(gs::vecs(gs::integers::<usize>().max_value(bytes.len())).max_size(8));
    let mut cuts: Vec<usize> = cuts.into_iter().chain([0, bytes.len()]).collect();
    cuts.sort_unstable();
    let mut reader = PageStreamReader::new(ConnectionNumber(1));
    let mut refused = None;
    for window in cuts.windows(2) {
        if let Err(error) = reader.on_bytes(&bytes[window[0]..window[1]]) {
            refused = Some(error);
            break;
        }
        assert!(reader.tracked_bytes() <= PAGE_ROOM_BYTES + LENGTH_PREFIX_BYTES);
    }
    match refused {
        Some(error) => {
            assert!(!fits, "a page within its room was refused: {error:?}");
            assert!(matches!(error, FramingError::OverPageRoom { .. }));
        }
        None => {
            assert!(fits, "a page past its room was read whole");
            assert_eq!(reader.on_fin().unwrap(), CheckedPage { items, end });
        }
    }
}

/// Only a stream that carries its whole frames, then exactly one ending,
/// then a clean finish yields a page; any cut of those bytes yields none.
#[hegel::test(test_cases = 200)]
fn a_page_is_checked_only_when_every_byte_arrived_before_a_clean_finish(tc: TestCase) {
    let count = tc.draw(gs::integers::<u8>().max_value(5));
    let items: Vec<RouterFrame> = (0..count)
        .map(|index| item(index, tc.draw(gs::integers::<usize>().max_value(300))))
        .collect();
    let end = whole(u32::from(count));
    let frame_lengths: Vec<usize> = items
        .iter()
        .map(|item| encoded(LinkMessage::PageItem(item.clone())).len())
        .chain([encoded(LinkMessage::PageEnd(end.clone())).len()])
        .collect();
    let bytes = page_bytes(&items, end.clone());
    let delivered = tc.draw(gs::integers::<usize>().max_value(bytes.len()));
    let mut reader = PageStreamReader::new(ConnectionNumber(1));
    reader.on_bytes(&bytes[..delivered]).unwrap();
    let result = reader.on_fin();
    if delivered == bytes.len() {
        assert_eq!(result.unwrap(), CheckedPage { items, end });
    } else {
        assert_eq!(
            result,
            Err(cut_page_refusal(&frame_lengths, delivered)),
            "a page cut after {delivered} of {} bytes must never check",
            bytes.len()
        );
    }
}

/// The exact refusal for a page whose stream finished after `delivered`
/// bytes of frames with these encoded lengths: no ending if it stopped
/// between frames, otherwise the frame it stopped inside, truncated in its
/// length prefix or in its body.
fn cut_page_refusal(frame_lengths: &[usize], delivered: usize) -> FramingError {
    let mut frame_start = 0;
    for &frame_len in frame_lengths {
        if delivered == frame_start {
            return FramingError::MissingEnding;
        }
        if delivered < frame_start + frame_len {
            let into_frame = delivered - frame_start;
            return if into_frame < LENGTH_PREFIX_BYTES {
                FramingError::TruncatedFrame {
                    received: into_frame,
                    expected: LENGTH_PREFIX_BYTES,
                }
            } else {
                FramingError::TruncatedFrame {
                    received: into_frame - LENGTH_PREFIX_BYTES,
                    expected: frame_len - LENGTH_PREFIX_BYTES,
                }
            };
        }
        frame_start += frame_len;
    }
    FramingError::MissingEnding
}
