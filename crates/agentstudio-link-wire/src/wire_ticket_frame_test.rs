//! The workspace ticket's bound at the frame boundary (pq-cryptography R4,
//! V3): a ticket of up to 16 KiB travels after the envelope and comes back
//! unchanged; one byte more is refused by the decoder before anything reads
//! the ticket; a ticket squeezed into the 4 KiB envelope is refused as an
//! oversized envelope.

use hegel::TestCase;
use hegel::generators as gs;

use super::*;
use crate::wire_frame_encoder::{
    ENVELOPE_LENGTH_BYTES, TAG_PAGE_REQUEST, TAG_PRESENT_WORKSPACE_TICKET,
    TAG_WORKSPACE_TICKET_ACCEPTED, encode_link_frame,
};
use crate::wire_messages::InvalidWorkspaceTicket;
use crate::wire_test_generators::{is_varied, seeded_bytes};
use agentstudio_test_support::{ReachTracker, campaign_settings};

const CONNECTION: u64 = 7;

/// A body as the encoder lays it out: envelope length, version, connection,
/// tag and `fields`, then `payload` after the envelope.
fn raw_body(tag: u8, fields: &[u8], payload: &[u8]) -> Vec<u8> {
    let envelope_len = ENVELOPE_LENGTH_BYTES + 2 + 8 + 1 + fields.len();
    let mut body = Vec::new();
    body.extend_from_slice(&u16::try_from(envelope_len).unwrap().to_be_bytes());
    body.extend_from_slice(&1_u16.to_be_bytes());
    body.extend_from_slice(&CONNECTION.to_be_bytes());
    body.push(tag);
    body.extend_from_slice(fields);
    body.extend_from_slice(payload);
    body
}

fn with_prefix(body: &[u8]) -> Vec<u8> {
    let mut framed = u32::try_from(body.len()).unwrap().to_be_bytes().to_vec();
    framed.extend_from_slice(body);
    framed
}

fn ticket_frame(bytes: Vec<u8>) -> LinkFrame {
    LinkFrame {
        version: WireVersion(1),
        connection: ConnectionNumber(CONNECTION),
        message: LinkMessage::PresentWorkspaceTicket(WorkspaceTicketBytes::new(bytes).unwrap()),
    }
}

#[test]
fn a_ticket_at_the_16_kib_limit_round_trips_after_the_envelope() {
    let ticket = seeded_bytes(1, MAX_WORKSPACE_TICKET_BYTES);
    let frame = ticket_frame(ticket.clone());

    let encoded = encode_link_frame(&frame).unwrap();
    let mut decoder = LinkFrameDecoder::new();
    let decoded = decoder.feed(&encoded).unwrap();

    assert_eq!(decoded, vec![frame]);
    // The envelope stays small: the ticket is the payload after it.
    assert_eq!(
        encoded.len(),
        LENGTH_PREFIX_BYTES + ENVELOPE_LENGTH_BYTES + 2 + 8 + 1 + ticket.len()
    );
}

#[test]
fn a_ticket_one_byte_over_the_limit_is_refused_at_the_frame_boundary() {
    let body = raw_body(
        TAG_PRESENT_WORKSPACE_TICKET,
        &[],
        &seeded_bytes(2, MAX_WORKSPACE_TICKET_BYTES + 1),
    );

    let mut decoder = LinkFrameDecoder::new();
    let refused = decoder.feed(&with_prefix(&body));

    assert_eq!(
        refused,
        Err(FramingError::OversizedWorkspaceTicket {
            len: MAX_WORKSPACE_TICKET_BYTES + 1
        })
    );
}

#[test]
fn the_ticket_carrier_refuses_an_empty_or_oversized_ticket() {
    assert_eq!(
        WorkspaceTicketBytes::new(Vec::new()),
        Err(InvalidWorkspaceTicket::Empty)
    );
    assert_eq!(
        WorkspaceTicketBytes::new(vec![1; MAX_WORKSPACE_TICKET_BYTES + 1]),
        Err(InvalidWorkspaceTicket::Oversized {
            len: MAX_WORKSPACE_TICKET_BYTES + 1
        })
    );
    assert_eq!(
        WorkspaceTicketBytes::new(vec![1; MAX_WORKSPACE_TICKET_BYTES])
            .unwrap()
            .len(),
        MAX_WORKSPACE_TICKET_BYTES
    );
}

#[test]
fn a_ticket_carried_inside_a_request_envelope_is_refused_as_oversized() {
    // A page request whose envelope tries to hold a whole ticket: the
    // per-request envelope stays bounded at 4 KiB (V3).
    let fields = seeded_bytes(3, MAX_WORKSPACE_TICKET_BYTES);
    let body = raw_body(TAG_PAGE_REQUEST, &fields, &[]);

    let refused = decode_link_body(&body);

    assert_eq!(
        refused,
        Err(FramingError::OversizedEnvelope {
            len: ENVELOPE_LENGTH_BYTES + 2 + 8 + 1 + fields.len()
        })
    );
}

#[test]
fn payload_bytes_after_a_ticket_answer_are_refused() {
    let body = raw_body(TAG_WORKSPACE_TICKET_ACCEPTED, &9_u64.to_be_bytes(), &[0xAB]);

    assert_eq!(
        decode_link_body(&body),
        Err(FramingError::MalformedEnvelope(
            "router bytes on a message without a frame"
        ))
    );
}

const BOUND_REACH: &[&str] = &[
    "an empty ticket refused as malformed",
    "a one-byte ticket carried",
    "a varied ticket below the limit carried",
    "a varied ticket at exactly 16 KiB carried",
    "a ticket at exactly one byte over refused at the boundary",
    "a ticket far over the limit refused at the boundary",
];

/// Any payload length from empty to twice the limit, with the limit, one
/// over it and the one-byte floor each drawn outright.
fn drawn_ticket_len(tc: &TestCase) -> usize {
    match tc.draw(gs::integers::<u8>().max_value(5)) {
        0 => MAX_WORKSPACE_TICKET_BYTES,
        1 => MAX_WORKSPACE_TICKET_BYTES + 1,
        2 => tc.draw(gs::integers::<usize>().max_value(1)),
        _ => tc.draw(gs::integers::<usize>().max_value(2 * MAX_WORKSPACE_TICKET_BYTES)),
    }
}

/// The decoder carries exactly the tickets in `1..=16 KiB` and refuses every
/// other length at the frame boundary, whatever its bytes.
#[test]
fn the_ticket_bound_holds_over_every_payload_length() {
    let mut reach = ReachTracker::new(BOUND_REACH);
    hegel::Hegel::new(|tc| ticket_bound_holds(&tc, &mut reach))
        .settings(campaign_settings("workspace ticket bound", 300))
        .run();
    reach.assert_all_reached();
}

fn ticket_bound_holds(tc: &TestCase, reach: &mut ReachTracker) {
    let len = drawn_ticket_len(tc);
    let payload = seeded_bytes(tc.draw(gs::integers::<u64>()), len);
    let body = raw_body(TAG_PRESENT_WORKSPACE_TICKET, &[], &payload);

    let mut decoder = LinkFrameDecoder::new();
    let verdict = decoder.feed(&with_prefix(&body));

    if len == 0 {
        assert_eq!(
            verdict,
            Err(FramingError::MalformedEnvelope("empty workspace ticket"))
        );
        reach.mark("an empty ticket refused as malformed");
    } else if len <= MAX_WORKSPACE_TICKET_BYTES {
        assert_eq!(verdict, Ok(vec![ticket_frame(payload.clone())]));
        if len == 1 {
            reach.mark("a one-byte ticket carried");
        } else if len == MAX_WORKSPACE_TICKET_BYTES && is_varied(&payload) {
            reach.mark("a varied ticket at exactly 16 KiB carried");
        } else if is_varied(&payload) {
            reach.mark("a varied ticket below the limit carried");
        }
    } else {
        assert_eq!(verdict, Err(FramingError::OversizedWorkspaceTicket { len }));
        if len == MAX_WORKSPACE_TICKET_BYTES + 1 {
            reach.mark("a ticket at exactly one byte over refused at the boundary");
        } else {
            reach.mark("a ticket far over the limit refused at the boundary");
        }
    }
}
