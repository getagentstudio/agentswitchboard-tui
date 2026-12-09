#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use hegel::TestCase;
use hegel::generators as gs;

use super::*;
use crate::wire_frame_encoder::encode_link_frame;
use crate::wire_limits::MAX_ITEM_BYTES;

fn frame(message: LinkMessage) -> LinkFrame {
    LinkFrame {
        version: WireVersion(1),
        connection: ConnectionNumber(3),
        message,
    }
}

fn page_item(len: usize) -> LinkFrame {
    frame(LinkMessage::PageItem(
        RouterFrame::new(vec![0xA5; len]).unwrap(),
    ))
}

fn decode_all(bytes: &[u8]) -> Result<Vec<LinkFrame>, FramingError> {
    let mut decoder = LinkFrameDecoder::new();
    let frames = decoder.feed(bytes)?;
    decoder.finish()?;
    Ok(frames)
}

#[test]
fn a_514_kib_body_passes_the_layered_size_limits() {
    // 2 KiB of envelope (a long search request is the widest real envelope
    // shape) plus 512 KiB of router bytes: decode_link_body accepts the
    // layered limits independently.
    let envelope_len = 2 * 1024;
    let mut body = Vec::new();
    body.extend_from_slice(&u16::try_from(envelope_len).unwrap().to_be_bytes());
    body.extend_from_slice(&1u16.to_be_bytes());
    body.extend_from_slice(&3u64.to_be_bytes());
    body.push(8); // page item
    body.resize(envelope_len, 0);
    body.extend(std::iter::repeat_n(7u8, MAX_ROUTER_FRAME_BYTES));
    assert_eq!(body.len(), 514 * 1024);
    // The padding is not a valid envelope field, so the layered limits pass
    // and only the envelope's own shape is refused.
    assert_eq!(
        decode_link_body(&body).unwrap_err(),
        FramingError::MalformedEnvelope("trailing envelope bytes")
    );
}

#[test]
fn a_body_of_exactly_516_kib_is_read_and_one_byte_more_is_refused_before_reserving() {
    let mut decoder = LinkFrameDecoder::new();
    let declared = MAX_LINK_BODY_BYTES + 1;
    let error = decoder
        .feed(&u32::try_from(declared).unwrap().to_be_bytes())
        .unwrap_err();
    assert_eq!(error, FramingError::OversizedLinkBody { declared });
    assert_eq!(decoder.largest_reservation(), 0, "no memory set aside");

    // Exactly 516 KiB: envelope padded so envelope + router frame == limit.
    let mut decoder = LinkFrameDecoder::new();
    let prefix = u32::try_from(MAX_LINK_BODY_BYTES).unwrap().to_be_bytes();
    decoder.feed(&prefix).unwrap();
    assert_eq!(decoder.largest_reservation(), MAX_LINK_BODY_BYTES);
}

#[test]
fn an_inner_router_frame_over_512_kib_is_refused_on_its_own() {
    assert_eq!(
        RouterFrame::new(vec![0; MAX_ROUTER_FRAME_BYTES + 1]).unwrap_err(),
        crate::wire_messages::OversizedRouterFrame {
            len: MAX_ROUTER_FRAME_BYTES + 1
        }
    );
    // Hand-built body: a small envelope plus 512 KiB + 1 router bytes, which
    // still fits the 516 KiB outer limit.
    let mut encoded = encode_link_frame(&page_item(16)).unwrap();
    encoded.truncate(encoded.len() - 16);
    encoded.extend(std::iter::repeat_n(0u8, MAX_ROUTER_FRAME_BYTES + 1));
    let body_len = u32::try_from(encoded.len() - LENGTH_PREFIX_BYTES).unwrap();
    encoded[..LENGTH_PREFIX_BYTES].copy_from_slice(&body_len.to_be_bytes());
    assert_eq!(
        decode_all(&encoded).unwrap_err(),
        FramingError::OversizedInnerFrame {
            len: MAX_ROUTER_FRAME_BYTES + 1
        }
    );
}

#[test]
fn a_384_kib_item_in_a_page_frame_is_carried_byte_for_byte_in_64_kib_parts() {
    let item: Vec<u8> = (0..MAX_ITEM_BYTES)
        .map(|index| (index % 251) as u8)
        .collect();
    let sent = frame(LinkMessage::PageItem(
        RouterFrame::new(item.clone()).unwrap(),
    ));
    let encoded = encode_link_frame(&sent).unwrap();
    let mut decoder = LinkFrameDecoder::new();
    let mut received = Vec::new();
    for part in encoded.chunks(64 * 1024) {
        received.extend(decoder.feed(part).unwrap());
    }
    decoder.finish().unwrap();
    let [
        LinkFrame {
            message: LinkMessage::PageItem(frame),
            ..
        },
    ] = received.as_slice()
    else {
        panic!("one page item expected, got {received:?}");
    };
    assert_eq!(frame.as_bytes(), item.as_slice());
}

#[test]
fn a_stream_cut_inside_a_frame_is_truncated_not_a_frame() {
    let encoded = encode_link_frame(&page_item(1000)).unwrap();
    let mut decoder = LinkFrameDecoder::new();
    assert!(decoder.feed(&encoded[..500]).unwrap().is_empty());
    assert!(matches!(
        decoder.finish(),
        Err(FramingError::TruncatedFrame { .. })
    ));
}

#[test]
fn router_bytes_on_a_message_without_a_frame_are_malformed() {
    let mut encoded = encode_link_frame(&frame(LinkMessage::Hello)).unwrap();
    encoded.push(0);
    let body_len = u32::try_from(encoded.len() - LENGTH_PREFIX_BYTES).unwrap();
    encoded[..LENGTH_PREFIX_BYTES].copy_from_slice(&body_len.to_be_bytes());
    assert!(matches!(
        decode_all(&encoded),
        Err(FramingError::MalformedEnvelope(_))
    ));
}

/// Arbitrary bytes never make the decoder reserve more than one maximal body,
/// and an oversized declaration never reserves anything.
#[hegel::test(test_cases = 300)]
fn arbitrary_bytes_never_reserve_beyond_one_link_body(tc: TestCase) {
    let declared = tc.draw(gs::integers::<u32>());
    let tail = tc.draw(gs::binary().max_size(64));
    let mut decoder = LinkFrameDecoder::new();
    let mut input = declared.to_be_bytes().to_vec();
    input.extend(tail);
    let result = decoder.feed(&input);
    assert!(decoder.largest_reservation() <= MAX_LINK_BODY_BYTES);
    if declared as usize > MAX_LINK_BODY_BYTES {
        assert_eq!(
            result.unwrap_err(),
            FramingError::OversizedLinkBody {
                declared: declared as usize
            }
        );
        assert_eq!(decoder.largest_reservation(), 0);
    }
}
