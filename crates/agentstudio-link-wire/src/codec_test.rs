#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use hegel::TestCase;
use hegel::generators as gs;

use super::*;
use crate::limits::MAX_ITEM_BYTES;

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
fn a_full_512_kib_router_frame_plus_its_envelope_is_a_valid_body_over_512_kib() {
    // A wrong build with a single 512 KiB outer cap refuses this body.
    let encoded = encode_link_frame(&page_item(MAX_ROUTER_FRAME_BYTES)).unwrap();
    let body_len = encoded.len() - LENGTH_PREFIX_BYTES;
    assert!(body_len > 512 * 1024, "body {body_len}");
    assert_eq!(
        decode_all(&encoded).unwrap(),
        vec![page_item(MAX_ROUTER_FRAME_BYTES)]
    );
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
        crate::messages::OversizedRouterFrame {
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
fn every_page_ending_round_trips_including_refused_with_its_reason() {
    let endings = [
        PageEnd::Whole {
            as_of: 99,
            item_count: 3,
        },
        PageEnd::Refused {
            reason: PageRefusalReason::NotAdmitted,
        },
        PageEnd::Refused {
            reason: PageRefusalReason::UnknownSession,
        },
        PageEnd::Refused {
            reason: PageRefusalReason::BadRequest,
        },
        PageEnd::Expired,
        PageEnd::Cancelled,
        PageEnd::Failed {
            reason: PageFailureReason::RouterUnreachable,
        },
        PageEnd::Failed {
            reason: PageFailureReason::NoProgress,
        },
        PageEnd::Failed {
            reason: PageFailureReason::DeadlinePassed,
        },
        PageEnd::Failed {
            reason: PageFailureReason::BadFrame,
        },
    ];
    for end in endings {
        let sent = frame(LinkMessage::PageEnd(end));
        assert_eq!(
            decode_all(&encode_link_frame(&sent).unwrap()).unwrap(),
            vec![sent]
        );
    }
}

#[test]
fn a_follow_ends_only_as_continue_start_again_or_stop() {
    // Exhaustive match: a fourth variant (a refusal, a protocol error or a
    // lost connection) would stop this compiling.
    fn named(end: FollowEnd) -> &'static str {
        match end {
            FollowEnd::Continue => "continue",
            FollowEnd::StartAgain => "start again",
            FollowEnd::Stop => "stop",
        }
    }
    for end in [FollowEnd::Continue, FollowEnd::StartAgain, FollowEnd::Stop] {
        let sent = frame(LinkMessage::FollowEnd(end));
        assert_eq!(
            decode_all(&encode_link_frame(&sent).unwrap()).unwrap(),
            vec![sent]
        );
        assert!(!named(end).is_empty());
    }
}

#[test]
fn a_version_refusal_and_a_command_stream_refusal_are_their_own_messages() {
    for message in [
        LinkMessage::ControlRefused(ControlRefusal::UnsupportedVersion {
            offered: 9,
            served: 1,
        }),
        LinkMessage::StreamRefused(StreamRefusal::CommandStreamReservedInM3),
        LinkMessage::StreamOpen(StreamHeader {
            application: ApplicationTag::Sessions,
            kind: StreamKind::Command,
        }),
    ] {
        let sent = frame(message);
        assert_eq!(
            decode_all(&encode_link_frame(&sent).unwrap()).unwrap(),
            vec![sent]
        );
    }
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

#[hegel::composite]
fn session_refs(tc: &TestCase) -> SessionRef {
    SessionRef {
        session_id: tc.draw(gs::text().max_size(MAX_SESSION_ID_BYTES / 4)),
        history: tc.draw(gs::integers::<u64>()),
    }
}

#[hegel::composite]
fn screen_focuses(tc: &TestCase) -> ScreenFocus {
    ScreenFocus {
        switch_number: SwitchNumber(tc.draw(gs::integers::<u64>())),
        session: tc.draw(session_refs()),
    }
}

#[hegel::composite]
fn router_frames(tc: &TestCase) -> RouterFrame {
    let len = tc.draw(gs::integers::<usize>().max_value(2048));
    let fill = tc.draw(gs::integers::<u8>());
    RouterFrame::new(vec![fill; len]).unwrap()
}

#[hegel::composite]
fn link_messages(tc: &TestCase) -> LinkMessage {
    match tc.draw(gs::integers::<u8>().max_value(11)) {
        0 => LinkMessage::StreamOpen(StreamHeader {
            application: ApplicationTag::Sessions,
            kind: tc.draw(gs::sampled_from(vec![
                StreamKind::Control,
                StreamKind::LiveFollow,
                StreamKind::Page,
                StreamKind::Command,
            ])),
        }),
        1 => LinkMessage::Hello,
        2 => LinkMessage::HelloAccepted,
        3 => LinkMessage::ControlRefused(ControlRefusal::UnsupportedVersion {
            offered: tc.draw(gs::integers::<u16>()),
            served: tc.draw(gs::integers::<u16>()),
        }),
        4 => LinkMessage::Switch(tc.draw(screen_focuses())),
        5 => LinkMessage::StreamRefused(tc.draw(gs::sampled_from(vec![
            StreamRefusal::CommandStreamReservedInM3,
            StreamRefusal::UnknownApplication,
            StreamRefusal::BeforeHello,
        ]))),
        6 => LinkMessage::PageRequest(PageRequest {
            request_id: RequestId(tc.draw(gs::integers::<u64>())),
            session: tc.draw(session_refs()),
            query: match tc.draw(gs::integers::<u8>().max_value(3)) {
                0 => PageQuery::History {
                    range: PageRange::Newest {
                        max_items: tc.draw(gs::integers::<u16>()),
                    },
                },
                1 => PageQuery::History {
                    range: PageRange::Before {
                        cursor: EventNumber(tc.draw(gs::integers::<u64>())),
                        as_of: EventNumber(tc.draw(gs::integers::<u64>())),
                        max_items: tc.draw(gs::integers::<u16>()),
                    },
                },
                2 => PageQuery::Search {
                    text: tc.draw(gs::text().max_size(MAX_SEARCH_TEXT_BYTES / 4)),
                },
                _ => PageQuery::Inspect {
                    event: EventNumber(tc.draw(gs::integers::<u64>())),
                },
            },
            focus: tc.draw(screen_focuses()),
        }),
        7 => LinkMessage::PageItem(tc.draw(router_frames())),
        8 => LinkMessage::PageEnd(tc.draw(gs::sampled_from(vec![
            PageEnd::Whole {
                as_of: 5,
                item_count: 2,
            },
            PageEnd::Refused {
                reason: PageRefusalReason::BadRequest,
            },
            PageEnd::Expired,
            PageEnd::Cancelled,
            PageEnd::Failed {
                reason: PageFailureReason::NoProgress,
            },
        ]))),
        9 => LinkMessage::FollowRequest(FollowRequest {
            session: tc.draw(session_refs()),
            start: if tc.draw(gs::booleans()) {
                FollowStart::Fresh
            } else {
                FollowStart::After {
                    position: EventNumber(tc.draw(gs::integers::<u64>())),
                }
            },
            focus: tc.draw(screen_focuses()),
        }),
        10 => LinkMessage::FollowEvent(FollowEvent {
            event: EventNumber(tc.draw(gs::integers::<u64>())),
            frame_count: tc.draw(gs::integers::<u64>()),
            frame: tc.draw(router_frames()),
        }),
        _ => LinkMessage::FollowEnd(tc.draw(gs::sampled_from(vec![
            FollowEnd::Continue,
            FollowEnd::StartAgain,
            FollowEnd::Stop,
        ]))),
    }
}

#[hegel::composite]
fn link_frames(tc: &TestCase) -> LinkFrame {
    LinkFrame {
        version: WireVersion(tc.draw(gs::integers::<u16>())),
        connection: ConnectionNumber(tc.draw(gs::integers::<u64>())),
        message: tc.draw(link_messages()),
    }
}

/// Encoding then decoding gives back every frame unchanged, however the
/// stream's bytes are split into parts.
#[hegel::test(test_cases = 300)]
fn frames_round_trip_across_any_split_of_the_stream(tc: TestCase) {
    let frames = tc.draw(gs::vecs(link_frames()).max_size(6));
    let stream: Vec<u8> = frames
        .iter()
        .flat_map(|frame| encode_link_frame(frame).unwrap())
        .collect();
    let mut cut_points =
        tc.draw(gs::vecs(gs::integers::<usize>().max_value(stream.len())).max_size(8));
    cut_points.sort_unstable();
    let mut decoder = LinkFrameDecoder::new();
    let mut decoded = Vec::new();
    let mut start = 0;
    for cut in cut_points.into_iter().chain([stream.len()]) {
        decoded.extend(decoder.feed(&stream[start..cut]).unwrap());
        start = cut;
    }
    decoder.finish().unwrap();
    assert_eq!(decoded, frames);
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
