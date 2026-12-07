#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use hegel::TestCase;
use hegel::generators as gs;

use super::*;
use crate::codec::encode_link_frame;
use crate::messages::{ConnectionNumber, LinkFrame, WireVersion};

fn encoded(message: LinkMessage) -> Vec<u8> {
    encode_link_frame(&LinkFrame {
        version: WireVersion(1),
        connection: ConnectionNumber(1),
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
    let mut reader = PageStreamReader::new();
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
    let mut reader = PageStreamReader::new();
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
        PageStreamReader::new().on_bytes(&bytes).unwrap_err(),
        FramingError::TrailingBytesAfterEnding
    );
}

#[test]
fn an_ending_with_no_clean_finish_is_missing_fin_and_hands_nothing_on() {
    let mut reader = PageStreamReader::new();
    reader
        .on_bytes(&page_bytes(&[item(1, 10)], whole(1)))
        .unwrap();
    assert_eq!(reader.on_reset(), FramingError::MissingFin);
}

#[test]
fn a_finish_with_no_ending_frame_is_missing_ending() {
    let mut reader = PageStreamReader::new();
    reader
        .on_bytes(&encoded(LinkMessage::PageItem(item(1, 10))))
        .unwrap();
    assert_eq!(reader.on_fin().unwrap_err(), FramingError::MissingEnding);
}

/// Only a stream that carries its whole frames, then exactly one ending,
/// then a clean finish yields a page; any cut of those bytes yields none.
#[hegel::test(test_cases = 200)]
fn a_page_is_checked_only_when_every_byte_arrived_before_a_clean_finish(tc: TestCase) {
    let count = tc.draw(gs::integers::<usize>().max_value(5));
    let items: Vec<RouterFrame> = (0..count)
        .map(|index| item(index as u8, tc.draw(gs::integers::<usize>().max_value(300))))
        .collect();
    let bytes = page_bytes(&items, whole(count as u32));
    let delivered = tc.draw(gs::integers::<usize>().max_value(bytes.len()));
    let mut reader = PageStreamReader::new();
    reader.on_bytes(&bytes[..delivered]).unwrap();
    let result = reader.on_fin();
    if delivered == bytes.len() {
        assert_eq!(
            result.unwrap(),
            CheckedPage {
                items,
                end: whole(count as u32)
            }
        );
    } else {
        assert!(result.is_err(), "a cut page must never check");
    }
}
