use hegel::TestCase;
use hegel::generators as gs;

use super::*;
use crate::wire_frame_decoder::{FramingError, LinkFrameDecoder};
use crate::wire_limits::MAX_ROUTER_FRAME_BYTES;
use crate::wire_messages::{
    ConnectionNumber, EventNumber, FollowEvent, FollowRequest, PageRequest, RequestId,
    StreamHeader, SwitchNumber, WireVersion,
};
use agentstudio_test_support::{ReachTracker, campaign_settings};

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

/// Every branch the codec round-trip campaign must reach: each message kind,
/// each page ending kind, and each field at its contract limit.
const CODEC_REACH: &[&str] = &[
    "message: stream open",
    "message: hello",
    "message: hello accepted",
    "message: control refused",
    "message: switch",
    "message: stream refused",
    "message: page request",
    "message: page item",
    "message: page end",
    "message: follow request",
    "message: follow event",
    "message: follow end",
    "page end: whole",
    "page end: refused",
    "page end: expired",
    "page end: cancelled",
    "page end: failed",
    "router frame at the 512 KiB limit",
    "session id at its byte limit",
    "search text at its byte limit",
    "a stream split inside a frame",
];

/// A length over the whole contract domain `0..=max`: small, exactly at the
/// limit, or anywhere up to it, so the limit itself is always reachable.
fn drawn_length(tc: &TestCase, max: usize) -> usize {
    match tc.draw(gs::integers::<u8>().max_value(2)) {
        0 => tc.draw(gs::integers::<usize>().max_value(64.min(max))),
        1 => max,
        _ => tc.draw(gs::integers::<usize>().max_value(max)),
    }
}

/// Text whose UTF-8 is at most `max_bytes`, in thirds: any Unicode text
/// short enough, ASCII exactly at the limit, or ASCII of any length up to it.
fn drawn_text(tc: &TestCase, max_bytes: usize) -> String {
    let ascii_of = |len: usize| {
        let fill = char::from(tc.draw(gs::integers::<u8>().min_value(b' ').max_value(b'~')));
        std::iter::repeat_n(fill, len).collect()
    };
    match tc.draw(gs::integers::<u8>().max_value(2)) {
        0 => tc.draw(gs::text().max_size(max_bytes / 4)),
        1 => ascii_of(max_bytes),
        _ => ascii_of(tc.draw(gs::integers::<usize>().max_value(max_bytes))),
    }
}

#[hegel::composite]
fn session_refs(tc: &TestCase) -> SessionRef {
    SessionRef {
        session_id: drawn_text(tc, MAX_SESSION_ID_BYTES),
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
    let len = drawn_length(tc, MAX_ROUTER_FRAME_BYTES);
    let fill = tc.draw(gs::integers::<u8>());
    RouterFrame::new(vec![fill; len]).unwrap()
}

#[hegel::composite]
fn page_ends(tc: &TestCase) -> PageEnd {
    match tc.draw(gs::integers::<u8>().max_value(4)) {
        0 => PageEnd::Whole {
            as_of: tc.draw(gs::integers::<u64>()),
            item_count: tc.draw(gs::integers::<u32>()),
        },
        1 => PageEnd::Refused {
            reason: tc.draw(gs::sampled_from(vec![
                PageRefusalReason::NotAdmitted,
                PageRefusalReason::UnknownSession,
                PageRefusalReason::BadRequest,
            ])),
        },
        2 => PageEnd::Expired,
        3 => PageEnd::Cancelled,
        _ => PageEnd::Failed {
            reason: tc.draw(gs::sampled_from(vec![
                PageFailureReason::RouterUnreachable,
                PageFailureReason::NoProgress,
                PageFailureReason::DeadlinePassed,
                PageFailureReason::BadFrame,
            ])),
        },
    }
}

#[hegel::composite]
fn page_queries(tc: &TestCase) -> PageQuery {
    // Search takes two of the five draws: its text limit is the rarest
    // boundary the campaign must reach.
    match tc.draw(gs::integers::<u8>().max_value(4)) {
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
        2 | 3 => PageQuery::Search {
            text: drawn_text(tc, MAX_SEARCH_TEXT_BYTES),
        },
        _ => PageQuery::Inspect {
            event: EventNumber(tc.draw(gs::integers::<u64>())),
        },
    }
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
            query: tc.draw(page_queries()),
            focus: tc.draw(screen_focuses()),
        }),
        7 => LinkMessage::PageItem(tc.draw(router_frames())),
        8 => LinkMessage::PageEnd(tc.draw(page_ends())),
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

/// The reach labels one round-tripped frame proves.
fn frame_labels(frame: &LinkFrame) -> Vec<&'static str> {
    let mut labels = Vec::new();
    let session_at_limit = |session: &SessionRef| session.session_id.len() == MAX_SESSION_ID_BYTES;
    let frame_at_limit = |frame: &RouterFrame| frame.len() == MAX_ROUTER_FRAME_BYTES;
    match &frame.message {
        LinkMessage::StreamOpen(_) => labels.push("message: stream open"),
        LinkMessage::Hello => labels.push("message: hello"),
        LinkMessage::HelloAccepted => labels.push("message: hello accepted"),
        LinkMessage::ControlRefused(_) => labels.push("message: control refused"),
        LinkMessage::Switch(focus) => {
            labels.push("message: switch");
            if session_at_limit(&focus.session) {
                labels.push("session id at its byte limit");
            }
        }
        LinkMessage::StreamRefused(_) => labels.push("message: stream refused"),
        LinkMessage::PageRequest(request) => {
            labels.push("message: page request");
            if session_at_limit(&request.session) || session_at_limit(&request.focus.session) {
                labels.push("session id at its byte limit");
            }
            if matches!(&request.query, PageQuery::Search { text } if text.len() == MAX_SEARCH_TEXT_BYTES)
            {
                labels.push("search text at its byte limit");
            }
        }
        LinkMessage::PageItem(item) => {
            labels.push("message: page item");
            if frame_at_limit(item) {
                labels.push("router frame at the 512 KiB limit");
            }
        }
        LinkMessage::PageEnd(end) => {
            labels.push("message: page end");
            labels.push(match end {
                PageEnd::Whole { .. } => "page end: whole",
                PageEnd::Refused { .. } => "page end: refused",
                PageEnd::Expired => "page end: expired",
                PageEnd::Cancelled => "page end: cancelled",
                PageEnd::Failed { .. } => "page end: failed",
            });
        }
        LinkMessage::FollowRequest(request) => {
            labels.push("message: follow request");
            if session_at_limit(&request.session) || session_at_limit(&request.focus.session) {
                labels.push("session id at its byte limit");
            }
        }
        LinkMessage::FollowEvent(event) => {
            labels.push("message: follow event");
            if frame_at_limit(&event.frame) {
                labels.push("router frame at the 512 KiB limit");
            }
        }
        LinkMessage::FollowEnd(_) => labels.push("message: follow end"),
    }
    labels
}

/// Encoding then decoding gives back every frame unchanged, however the
/// stream's bytes are split into parts, over the whole contract domain: every
/// message and ending kind, Router frames up to 512 KiB and text fields up to
/// their byte limits. The campaign fails unless every kind and limit was
/// round-tripped.
#[test]
fn frames_round_trip_across_any_split_of_the_stream() {
    let mut reach = ReachTracker::new(CODEC_REACH);
    hegel::Hegel::new(|tc| frames_round_trip(&tc, &mut reach))
        .settings(campaign_settings("wire codec round trip", 300))
        .run();
    println!("wire codec round-trip reach: {reach:?}");
    reach.assert_all_reached();
}

fn frames_round_trip(tc: &TestCase, reach: &mut ReachTracker) {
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
    let mut split_inside_a_frame = false;
    for cut in cut_points.into_iter().chain([stream.len()]) {
        decoded.extend(decoder.feed(&stream[start..cut]).unwrap());
        split_inside_a_frame |= decoder.has_partial_frame();
        start = cut;
    }
    decoder.finish().unwrap();
    assert_eq!(decoded, frames);
    for frame in &frames {
        for label in frame_labels(frame) {
            reach.mark(label);
        }
    }
    if split_inside_a_frame {
        reach.mark("a stream split inside a frame");
    }
}
