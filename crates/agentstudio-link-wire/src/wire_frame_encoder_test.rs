//! Pinned codec examples. The generated round-trip campaign over the whole
//! contract domain lives in `wire_frame_round_trip_test.rs`.

use super::*;
use crate::wire_frame_decoder::{FramingError, LinkFrameDecoder};
use crate::wire_limits::MAX_ROUTER_FRAME_BYTES;
use crate::wire_messages::{ConnectionNumber, RouterFrame, StreamHeader, WireVersion};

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
fn a_follow_ends_only_as_continue_start_again_stop_or_not_admitted() {
    // Exhaustive match: another variant (a protocol error or a lost
    // connection) would stop this compiling. Not admitted is the pushed
    // revocation's own ending (R54, gw/DEL-02 seam decision 4).
    fn named(end: FollowEnd) -> &'static str {
        match end {
            FollowEnd::Continue => "continue",
            FollowEnd::StartAgain => "start again",
            FollowEnd::Stop => "stop",
            FollowEnd::NotAdmitted => "not admitted",
        }
    }
    for end in [
        FollowEnd::Continue,
        FollowEnd::StartAgain,
        FollowEnd::Stop,
        FollowEnd::NotAdmitted,
    ] {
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
