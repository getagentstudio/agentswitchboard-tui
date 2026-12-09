//! The codec round-trip campaign: generated frames are encoded, the stream is
//! cut at generated points, and the decoder must give back every frame
//! unchanged. The input domain is the whole contract: any number of frames,
//! any number of cuts anywhere in the stream, every message kind and every
//! named variant inside it, varied text up to each field's byte limit and
//! varied payload bytes up to the 512 KiB Router frame. A campaign-owned
//! `ReachTracker` fails the run unless each kind, variant and limit was
//! round-tripped.

use hegel::TestCase;
use hegel::generators as gs;

use super::*;
use crate::wire_frame_decoder::LinkFrameDecoder;
use crate::wire_limits::MAX_ROUTER_FRAME_BYTES;
use crate::wire_messages::{
    ConnectionNumber, EventNumber, FollowEvent, FollowRequest, PageRequest, RequestId,
    StreamHeader, SwitchNumber, WireVersion,
};
use agentstudio_test_support::{ReachTracker, campaign_settings};

/// Every branch the campaign must reach, each marked only after the decoded
/// frames equal the generated ones.
const CODEC_REACH: &[&str] = &[
    "message: stream open",
    "message: hello",
    "message: hello accepted",
    "message: control refused",
    "message: switch",
    "message: page request",
    "message: page item",
    "message: follow request",
    "message: follow event",
    "stream refused: command stream reserved in M3",
    "stream refused: unknown application",
    "stream refused: before hello",
    "page end: whole",
    "page end: refused, not admitted",
    "page end: refused, unknown session",
    "page end: refused, bad request",
    "page end: expired",
    "page end: cancelled",
    "page end: failed, router unreachable",
    "page end: failed, no progress",
    "page end: failed, deadline passed",
    "page end: failed, bad frame",
    "follow end: continue",
    "follow end: start again",
    "follow end: stop",
    "router frame of varied bytes at the 512 KiB limit",
    "session id of varied characters at its byte limit",
    "search text of varied characters at its byte limit",
    "text with multi-byte UTF-8 characters",
    "a stream of more than eight frames",
    "a stream cut in more than eight places",
    "a stream split inside a frame",
];

/// Printable ASCII, the alphabet of the varied at-limit text draws.
const PRINTABLE_ASCII: &str = " !\"#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`abcdefghijklmnopqrstuvwxyz{|}~";

/// Payloads up to this many bytes are drawn byte by byte; longer ones are
/// expanded from a drawn seed, so drawing stays fast up to 512 KiB.
const DRAWN_PAYLOAD_BYTES: usize = 4096;

/// A length over the whole contract domain `0..=max`: small, exactly at the
/// limit, or anywhere up to it, so the limit itself is always reachable.
fn drawn_length(tc: &TestCase, max: usize) -> usize {
    match tc.draw(gs::integers::<u8>().max_value(2)) {
        0 => tc.draw(gs::integers::<usize>().max_value(64.min(max))),
        1 => max,
        _ => tc.draw(gs::integers::<usize>().max_value(max)),
    }
}

/// Text whose UTF-8 is at most `max_bytes`, in thirds: varied printable ASCII
/// exactly at the limit, any Unicode text cut back to the byte limit on a
/// character boundary, or varied printable ASCII of any length up to it.
/// The at-limit third expands one drawn seed, so a long stream of frames
/// holding limit-length text still fits the test case's draw budget; it is
/// branch 0 because Hegel draws a range's boundaries most often.
fn drawn_text(tc: &TestCase, max_bytes: usize) -> String {
    match tc.draw(gs::integers::<u8>().max_value(2)) {
        0 => seeded_ascii(tc.draw(gs::integers::<u64>()), max_bytes),
        1 => within_bytes(tc.draw(gs::text().max_size(max_bytes)), max_bytes),
        _ => tc.draw(gs::text().alphabet(PRINTABLE_ASCII).max_size(max_bytes)),
    }
}

/// `len` printable ASCII characters that differ by position, from `seed`.
fn seeded_ascii(seed: u64, len: usize) -> String {
    let alphabet = PRINTABLE_ASCII.as_bytes();
    seeded_bytes(seed, len)
        .into_iter()
        .map(|byte| char::from(alphabet[usize::from(byte) % alphabet.len()]))
        .collect()
}

/// The longest prefix of `text` whose UTF-8 fits in `max_bytes`.
fn within_bytes(text: String, max_bytes: usize) -> String {
    let mut used = 0;
    text.chars()
        .take_while(|character| {
            used += character.len_utf8();
            used <= max_bytes
        })
        .collect()
}

/// `len` bytes that differ by position, expanded from `seed` (splitmix64),
/// so a reordering or a repeated chunk anywhere in the payload is visible.
fn seeded_bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed;
    let mut bytes = Vec::with_capacity(len);
    while bytes.len() < len {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = state;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        mixed ^= mixed >> 31;
        let wanted = (len - bytes.len()).min(8);
        bytes.extend(mixed.to_le_bytes().into_iter().take(wanted));
    }
    bytes
}

/// True when the text uses more than one distinct character.
fn is_varied(text: &str) -> bool {
    let mut characters = text.chars();
    characters
        .next()
        .is_some_and(|first| characters.any(|other| other != first))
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
    let bytes = if len <= DRAWN_PAYLOAD_BYTES {
        tc.draw(gs::binary().min_size(len).max_size(len))
    } else {
        seeded_bytes(tc.draw(gs::integers::<u64>()), len)
    };
    RouterFrame::new(bytes).unwrap()
}

/// Every named page ending drawn from one flat choice, so no reason hides
/// behind a nested draw and each is as likely as each other.
#[hegel::composite]
fn page_ends(tc: &TestCase) -> PageEnd {
    let refused = |reason| PageEnd::Refused { reason };
    let failed = |reason| PageEnd::Failed { reason };
    match tc.draw(gs::integers::<u8>().max_value(9)) {
        0 => PageEnd::Whole {
            as_of: tc.draw(gs::integers::<u64>()),
            item_count: tc.draw(gs::integers::<u32>()),
        },
        1 => refused(PageRefusalReason::NotAdmitted),
        2 => refused(PageRefusalReason::UnknownSession),
        3 => refused(PageRefusalReason::BadRequest),
        4 => PageEnd::Expired,
        5 => PageEnd::Cancelled,
        6 => failed(PageFailureReason::RouterUnreachable),
        7 => failed(PageFailureReason::NoProgress),
        8 => failed(PageFailureReason::DeadlinePassed),
        _ => failed(PageFailureReason::BadFrame),
    }
}

#[hegel::composite]
fn page_queries(tc: &TestCase) -> PageQuery {
    // Search takes two of the five draws, at the boundary end of the range:
    // its text limit is the rarest boundary the campaign must reach.
    match tc.draw(gs::integers::<u8>().max_value(4)) {
        0 | 1 => PageQuery::Search {
            text: drawn_text(tc, MAX_SEARCH_TEXT_BYTES),
        },
        2 => PageQuery::History {
            range: PageRange::Newest {
                max_items: tc.draw(gs::integers::<u16>()),
            },
        },
        3 => PageQuery::History {
            range: PageRange::Before {
                cursor: EventNumber(tc.draw(gs::integers::<u64>())),
                as_of: EventNumber(tc.draw(gs::integers::<u64>())),
                max_items: tc.draw(gs::integers::<u16>()),
            },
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

/// The reach labels a session's or search's text proves.
fn text_labels(text: &str, max_bytes: usize, at_limit: &'static str) -> Vec<&'static str> {
    let mut labels = Vec::new();
    if text.len() == max_bytes && is_varied(text) {
        labels.push(at_limit);
    }
    if !text.is_ascii() {
        labels.push("text with multi-byte UTF-8 characters");
    }
    labels
}

fn session_labels(session: &SessionRef) -> Vec<&'static str> {
    text_labels(
        &session.session_id,
        MAX_SESSION_ID_BYTES,
        "session id of varied characters at its byte limit",
    )
}

fn payload_labels(frame: &RouterFrame) -> Vec<&'static str> {
    let bytes = frame.as_bytes();
    let varied = bytes
        .first()
        .is_some_and(|first| bytes.iter().any(|byte| byte != first));
    if frame.len() == MAX_ROUTER_FRAME_BYTES && varied {
        vec!["router frame of varied bytes at the 512 KiB limit"]
    } else {
        Vec::new()
    }
}

/// The reach labels one round-tripped frame proves.
fn frame_labels(frame: &LinkFrame) -> Vec<&'static str> {
    match &frame.message {
        LinkMessage::StreamOpen(_) => vec!["message: stream open"],
        LinkMessage::Hello => vec!["message: hello"],
        LinkMessage::HelloAccepted => vec!["message: hello accepted"],
        LinkMessage::ControlRefused(_) => vec!["message: control refused"],
        LinkMessage::Switch(focus) => {
            let mut labels = vec!["message: switch"];
            labels.extend(session_labels(&focus.session));
            labels
        }
        LinkMessage::StreamRefused(refusal) => vec![match refusal {
            StreamRefusal::CommandStreamReservedInM3 => {
                "stream refused: command stream reserved in M3"
            }
            StreamRefusal::UnknownApplication => "stream refused: unknown application",
            StreamRefusal::BeforeHello => "stream refused: before hello",
        }],
        LinkMessage::PageRequest(request) => {
            let mut labels = vec!["message: page request"];
            labels.extend(session_labels(&request.session));
            labels.extend(session_labels(&request.focus.session));
            if let PageQuery::Search { text } = &request.query {
                labels.extend(text_labels(
                    text,
                    MAX_SEARCH_TEXT_BYTES,
                    "search text of varied characters at its byte limit",
                ));
            }
            labels
        }
        LinkMessage::PageItem(item) => {
            let mut labels = vec!["message: page item"];
            labels.extend(payload_labels(item));
            labels
        }
        LinkMessage::PageEnd(end) => vec![page_end_label(end)],
        LinkMessage::FollowRequest(request) => {
            let mut labels = vec!["message: follow request"];
            labels.extend(session_labels(&request.session));
            labels.extend(session_labels(&request.focus.session));
            labels
        }
        LinkMessage::FollowEvent(event) => {
            let mut labels = vec!["message: follow event"];
            labels.extend(payload_labels(&event.frame));
            labels
        }
        LinkMessage::FollowEnd(end) => vec![match end {
            FollowEnd::Continue => "follow end: continue",
            FollowEnd::StartAgain => "follow end: start again",
            FollowEnd::Stop => "follow end: stop",
        }],
    }
}

/// One label per named page ending, reason included.
fn page_end_label(end: &PageEnd) -> &'static str {
    match end {
        PageEnd::Whole { .. } => "page end: whole",
        PageEnd::Refused { reason } => match reason {
            PageRefusalReason::NotAdmitted => "page end: refused, not admitted",
            PageRefusalReason::UnknownSession => "page end: refused, unknown session",
            PageRefusalReason::BadRequest => "page end: refused, bad request",
        },
        PageEnd::Expired => "page end: expired",
        PageEnd::Cancelled => "page end: cancelled",
        PageEnd::Failed { reason } => match reason {
            PageFailureReason::RouterUnreachable => "page end: failed, router unreachable",
            PageFailureReason::NoProgress => "page end: failed, no progress",
            PageFailureReason::DeadlinePassed => "page end: failed, deadline passed",
            PageFailureReason::BadFrame => "page end: failed, bad frame",
        },
    }
}

/// Encoding then decoding gives back every frame unchanged, however the
/// stream's bytes are cut into parts, over the whole contract domain. The
/// campaign fails unless every kind, variant and limit was round-tripped.
#[test]
fn frames_round_trip_across_any_split_of_the_stream() {
    let mut reach = ReachTracker::new(CODEC_REACH);
    hegel::Hegel::new(|tc| frames_round_trip(&tc, &mut reach))
        .settings(campaign_settings("wire codec round trip", 1000))
        .run();
    println!("wire codec round-trip reach: {reach:?}");
    reach.assert_all_reached();
}

fn frames_round_trip(tc: &TestCase, reach: &mut ReachTracker) {
    let frames = tc.draw(gs::vecs(link_frames()));
    let stream: Vec<u8> = frames
        .iter()
        .flat_map(|frame| encode_link_frame(frame).unwrap())
        .collect();
    let mut cut_points = tc.draw(gs::vecs(gs::integers::<usize>().max_value(stream.len())));
    cut_points.sort_unstable();
    let cuts = cut_points.len();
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
    if frames.len() > 8 {
        reach.mark("a stream of more than eight frames");
    }
    if cuts > 8 {
        reach.mark("a stream cut in more than eight places");
    }
    if split_inside_a_frame {
        reach.mark("a stream split inside a frame");
    }
}
