//! The codec round-trip campaign: generated frames are encoded, the stream is
//! cut at generated points, and the decoder must give back every frame
//! unchanged. The input domain is the whole contract: any number of frames,
//! any number of cuts anywhere in the stream, every message kind and every
//! named variant inside it, varied text up to each field's byte limit and
//! varied payload bytes up to the 512 KiB Router frame, and the M4 command
//! messages up to their own bounds (`wire_command_generators`). A campaign-owned
//! `ReachTracker` fails the run unless each kind, variant and limit was
//! round-tripped.

use hegel::TestCase;
use hegel::generators as gs;

use super::*;
use crate::read_endings::{RouterReply, TicketRefusalReason};
use crate::wire_command_generators::{
    COMMAND_CODEC_REACH, command_frame_labels, drawn_command_message,
};
use crate::wire_frame_decoder::LinkFrameDecoder;
use crate::wire_limits::{MAX_ROUTER_FRAME_BYTES, MAX_WORKSPACE_TICKET_BYTES};
use crate::wire_messages::{
    ConnectionNumber, EventNumber, FollowEvent, FollowPiece, FollowRequest,
    MAX_ROUTER_CALL_ARGUMENTS_BYTES, PageRequest, RequestId, RouterCallArguments, RouterFrame,
    RouterReadTool, StreamHeader, SwitchNumber, WireVersion, WorkspaceTicketBytes,
};
use crate::wire_test_generators::{
    drawn_length, is_varied, seeded_bytes, varied_frame, varied_ticket,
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
    "stream refused: ticket required",
    "stream refused: identity not current",
    "message: present workspace ticket",
    "message: workspace ticket accepted",
    "workspace ticket of varied bytes at the 16 KiB limit",
    "workspace ticket of one byte",
    "ticket refused: malformed",
    "ticket refused: invalid signature",
    "ticket refused: expired",
    "ticket refused: revoked or stale fence",
    "ticket refused: wrong target",
    "ticket refused: identity not current",
    "ticket refused: refresh identity mismatch",
    "ticket refused: authority unavailable",
    "page end: whole",
    "page end: refused, not admitted",
    "page end: refused, unknown session",
    "page end: refused, bad request",
    "page end: refused, ticket required",
    "page end: refused, identity not current",
    "page end: expired",
    "page end: cancelled",
    "page end: failed, router unreachable",
    "page end: failed, no progress",
    "page end: failed, deadline passed",
    "page end: failed, bad frame",
    "follow end: continue",
    "follow end: start again",
    "follow end: stop",
    "follow end: not admitted",
    "page end: answered",
    "page end: answered with a reply at the 512 KiB limit",
    "message: follow piece",
    "page request: router call",
    "read capabilities",
    "read start options",
    "machine start without a session",
    "find files",
    "account options",
    "router call arguments of varied bytes at the 16 KiB limit",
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

/// True when the text uses more than one distinct character.
fn is_varied_text(text: &str) -> bool {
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
    varied_frame(tc, drawn_length(tc, MAX_ROUTER_FRAME_BYTES))
}

/// Every ending can be drawn directly, including a full-size answered page.
#[hegel::composite]
fn page_ends(tc: &TestCase) -> PageEnd {
    let refused = |reason| PageEnd::Refused { reason };
    let failed = |reason| PageEnd::Failed { reason };
    match tc.draw(gs::integers::<u8>().max_value(13)) {
        13 => PageEnd::Answered {
            item_count: tc.draw(gs::integers::<u32>()),
            reply: Box::new(
                RouterReply::new(varied_frame(tc, MAX_ROUTER_FRAME_BYTES).into_bytes()).unwrap(),
            ),
        },
        12 => PageEnd::Answered {
            item_count: tc.draw(gs::integers::<u32>()),
            reply: Box::new(
                RouterReply::new(tc.draw(router_frames()).into_bytes())
                    .unwrap_or_else(|| RouterReply::new(vec![0]).unwrap()),
            ),
        },
        0 => PageEnd::Whole {
            as_of: tc.draw(gs::integers::<u64>()),
            item_count: tc.draw(gs::integers::<u32>()),
        },
        1 => refused(PageRefusalReason::NotAdmitted),
        2 => refused(PageRefusalReason::UnknownSession),
        3 => refused(PageRefusalReason::BadRequest),
        4 => refused(PageRefusalReason::TicketRequired),
        5 => refused(PageRefusalReason::IdentityNotCurrent),
        6 => PageEnd::Expired,
        7 => PageEnd::Cancelled,
        8 => failed(PageFailureReason::RouterUnreachable),
        9 => failed(PageFailureReason::NoProgress),
        10 => failed(PageFailureReason::DeadlinePassed),
        _ => failed(PageFailureReason::BadFrame),
    }
}

/// A workspace ticket over its whole domain `1..=16 KiB`, the limit and the
/// one-byte floor each drawn outright.
#[hegel::composite]
fn workspace_tickets(tc: &TestCase) -> WorkspaceTicketBytes {
    let len = match tc.draw(gs::integers::<u8>().max_value(3)) {
        0 => MAX_WORKSPACE_TICKET_BYTES,
        1 => 1,
        _ => drawn_length(tc, MAX_WORKSPACE_TICKET_BYTES).max(1),
    };
    varied_ticket(tc, len)
}

const TICKET_REFUSALS: [TicketRefusalReason; 8] = [
    TicketRefusalReason::Malformed,
    TicketRefusalReason::InvalidSignature,
    TicketRefusalReason::Expired,
    TicketRefusalReason::RevokedOrStaleFence,
    TicketRefusalReason::WrongTarget,
    TicketRefusalReason::IdentityNotCurrent,
    TicketRefusalReason::RefreshIdentityMismatch,
    TicketRefusalReason::AuthorityUnavailable,
];

#[hegel::composite]
fn page_queries(tc: &TestCase) -> PageQuery {
    // Search takes two of the five draws, at the boundary end of the range:
    // its text limit is the rarest boundary the campaign must reach.
    match tc.draw(gs::integers::<u8>().max_value(5)) {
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
        4 => PageQuery::Inspect {
            event: EventNumber(tc.draw(gs::integers::<u64>())),
        },
        _ => PageQuery::RouterCall {
            tool: tc.draw(gs::sampled_from(vec![
                RouterReadTool::Page,
                RouterReadTool::Search,
                RouterReadTool::Inspect,
                RouterReadTool::WaitingApprovals,
                RouterReadTool::Capabilities,
                RouterReadTool::StartOptions,
                RouterReadTool::FilesFind,
                RouterReadTool::AccountOptions,
            ])),
            arguments: tc.draw(router_call_arguments()),
        },
    }
}

/// Router call arguments over their whole domain `1..=16 KiB`, the limit
/// drawn outright.
#[hegel::composite]
fn router_call_arguments(tc: &TestCase) -> RouterCallArguments {
    let len = if tc.draw(gs::booleans()) {
        MAX_ROUTER_CALL_ARGUMENTS_BYTES
    } else {
        drawn_length(tc, MAX_ROUTER_CALL_ARGUMENTS_BYTES).max(1)
    };
    RouterCallArguments::new(seeded_bytes(tc.draw(gs::integers::<u64>()), len)).unwrap()
}

#[hegel::composite]
fn link_messages(tc: &TestCase) -> LinkMessage {
    match tc.draw(gs::integers::<u8>().max_value(18)) {
        16..=18 => drawn_command_message(tc, tc.draw(session_refs())),
        15 => LinkMessage::FollowPiece(FollowPiece {
            frame_count: tc.draw(gs::integers::<u64>()),
            frame: tc.draw(router_frames()),
        }),
        12 => LinkMessage::PresentWorkspaceTicket(tc.draw(workspace_tickets())),
        13 => LinkMessage::WorkspaceTicketAccepted {
            grant_generation: tc.draw(gs::integers::<u64>()),
        },
        14 => {
            LinkMessage::WorkspaceTicketRefused(tc.draw(gs::sampled_from(TICKET_REFUSALS.to_vec())))
        }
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
            StreamRefusal::CommandStreamsFull,
            StreamRefusal::UnknownApplication,
            StreamRefusal::BeforeHello,
            StreamRefusal::TicketRequired,
            StreamRefusal::IdentityNotCurrent,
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
            FollowEnd::NotAdmitted,
        ]))),
    }
}

#[hegel::composite]
fn link_frames(tc: &TestCase) -> LinkFrame {
    if tc.draw(gs::integers::<u8>().max_value(30)) == 30 {
        return LinkFrame {
            version: WireVersion(2),
            connection: ConnectionNumber(tc.draw(gs::integers::<u64>())),
            message: LinkMessage::StartOptions {
                request_id: RequestId(tc.draw(gs::integers::<u64>())),
                arguments: tc.draw(router_call_arguments()),
            },
        };
    }
    let mut version = WireVersion(tc.draw(gs::integers::<u16>()));
    let connection = ConnectionNumber(tc.draw(gs::integers::<u64>()));
    let message = tc.draw(link_messages());
    // Only messages valid for their declared version enter the round-trip stream.
    version = version.max(match &message {
        LinkMessage::CommandCall(call) => call.kind.min_wire_version(),
        LinkMessage::PageRequest(request) => request.query.min_wire_version(),
        _ => version,
    });
    LinkFrame {
        version,
        connection,
        message,
    }
}

/// The reach labels a session's or search's text proves.
fn text_labels(text: &str, max_bytes: usize, at_limit: &'static str) -> Vec<&'static str> {
    let mut labels = Vec::new();
    if text.len() == max_bytes && is_varied_text(text) {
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
    if frame.len() == MAX_ROUTER_FRAME_BYTES && is_varied(frame.as_bytes()) {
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
            StreamRefusal::CommandStreamsFull => "stream refused: command stream reserved in M3",
            StreamRefusal::UnknownApplication => "stream refused: unknown application",
            StreamRefusal::BeforeHello => "stream refused: before hello",
            StreamRefusal::TicketRequired => "stream refused: ticket required",
            StreamRefusal::IdentityNotCurrent => "stream refused: identity not current",
        }],
        LinkMessage::PresentWorkspaceTicket(ticket) => {
            let mut labels = vec!["message: present workspace ticket"];
            if ticket.len() == MAX_WORKSPACE_TICKET_BYTES && is_varied(ticket.as_bytes()) {
                labels.push("workspace ticket of varied bytes at the 16 KiB limit");
            }
            if ticket.len() == 1 {
                labels.push("workspace ticket of one byte");
            }
            labels
        }
        LinkMessage::WorkspaceTicketAccepted { .. } => vec!["message: workspace ticket accepted"],
        LinkMessage::WorkspaceTicketRefused(reason) => vec![match reason {
            TicketRefusalReason::Malformed => "ticket refused: malformed",
            TicketRefusalReason::InvalidSignature => "ticket refused: invalid signature",
            TicketRefusalReason::Expired => "ticket refused: expired",
            TicketRefusalReason::RevokedOrStaleFence => "ticket refused: revoked or stale fence",
            TicketRefusalReason::WrongTarget => "ticket refused: wrong target",
            TicketRefusalReason::IdentityNotCurrent => "ticket refused: identity not current",
            TicketRefusalReason::RefreshIdentityMismatch => {
                "ticket refused: refresh identity mismatch"
            }
            TicketRefusalReason::AuthorityUnavailable => "ticket refused: authority unavailable",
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
            if let PageQuery::RouterCall { arguments, tool } = &request.query {
                match tool {
                    RouterReadTool::Capabilities => labels.push("read capabilities"),
                    RouterReadTool::StartOptions => labels.push("read start options"),
                    RouterReadTool::AccountOptions => labels.push("account options"),
                    RouterReadTool::FilesFind => labels.push("find files"),
                    _ => {}
                }
                labels.push("page request: router call");
                if arguments.as_bytes().len() == MAX_ROUTER_CALL_ARGUMENTS_BYTES
                    && is_varied(arguments.as_bytes())
                {
                    labels.push("router call arguments of varied bytes at the 16 KiB limit");
                }
            }
            labels
        }
        LinkMessage::StartOptions { .. } => vec!["machine start without a session"],
        LinkMessage::PageItem(item) => {
            let mut labels = vec!["message: page item"];
            labels.extend(payload_labels(item));
            labels
        }
        LinkMessage::FollowPiece(piece) => {
            let mut labels = vec!["message: follow piece"];
            labels.extend(payload_labels(&piece.frame));
            labels
        }
        LinkMessage::PageEnd(end) => {
            let mut labels = vec![page_end_label(end)];
            if let PageEnd::Answered { reply, .. } = end
                && reply.len() == MAX_ROUTER_FRAME_BYTES
                && is_varied(reply.as_bytes())
            {
                labels.push("page end: answered with a reply at the 512 KiB limit");
            }
            labels
        }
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
            FollowEnd::NotAdmitted => "follow end: not admitted",
        }],
        LinkMessage::CommandCall(call) => {
            let mut labels = command_frame_labels(&frame.message);
            labels.extend(session_labels(&call.session));
            labels
        }
        LinkMessage::CommandPiece(piece) => {
            let mut labels = command_frame_labels(&frame.message);
            labels.extend(session_labels(&piece.session));
            labels
        }
        LinkMessage::CommandReply(_) => command_frame_labels(&frame.message),
    }
}

/// One label per named page ending, reason included.
fn page_end_label(end: &PageEnd) -> &'static str {
    match end {
        PageEnd::Whole { .. } => "page end: whole",
        PageEnd::Answered { .. } => "page end: answered",
        PageEnd::Refused { reason } => match reason {
            PageRefusalReason::NotAdmitted => "page end: refused, not admitted",
            PageRefusalReason::UnknownSession => "page end: refused, unknown session",
            PageRefusalReason::BadRequest => "page end: refused, bad request",
            PageRefusalReason::TicketRequired => "page end: refused, ticket required",
            PageRefusalReason::IdentityNotCurrent => "page end: refused, identity not current",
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
    let required: Vec<&'static str> = CODEC_REACH
        .iter()
        .chain(COMMAND_CODEC_REACH)
        .copied()
        .collect();
    let mut reach = ReachTracker::new(&required);
    hegel::Hegel::new(|tc| frames_round_trip(&tc, &mut reach))
        .settings(campaign_settings("wire codec round trip", 3000))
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
