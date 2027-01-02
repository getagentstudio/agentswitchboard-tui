//! Generators and reach labels for the upward command messages, shared by
//! the codec round-trip campaign: every call kind, refusal reason and
//! outcome drawn from one flat choice, and each bound (384 KiB arguments,
//! 16 KiB pieces, the 128-byte stage id, the 512 KiB reply) reachable
//! exactly at its limit.

use hegel::TestCase;
use hegel::generators as gs;

use crate::command_messages::{
    COMMAND_CALL_KINDS, COMMAND_REFUSAL_REASONS, CommandArguments, CommandCallKind,
    CommandRefusalReason, CommandWireOutcome, MAX_STAGE_ID_BYTES, StagePieceBytes,
};
use crate::read_endings::RouterReply;
use crate::wire_limits::{COMMAND_INLINE_MAX_BYTES, MAX_ROUTER_FRAME_BYTES, STAGE_PIECE_MAX_BYTES};
use crate::wire_messages::{
    CommandCall, CommandPiece, CommandReply, LinkMessage, RequestId, SessionRef,
};
use crate::wire_test_generators::{drawn_length, is_varied, seeded_bytes, varied_bytes};

/// Every command branch the codec campaign must reach.
pub(crate) const COMMAND_CODEC_REACH: &[&str] = &[
    "command call: submit",
    "command call: interrupt",
    "command call: status",
    "command call: stage begin",
    "command call: stage finalize",
    "command call: stage cancel",
    "command call: body range",
    "command call: settings change",
    "command call: account switch",
    "command call arguments of varied bytes at the 384 KiB inline bound",
    "command call arguments of one byte",
    "command piece",
    "stage piece of varied bytes at the 16 KiB piece size",
    "stage id of varied characters at its byte limit",
    "stage id with multi-byte UTF-8 characters",
    "command reply: answered",
    "command reply: answered with a reply at the 512 KiB limit",
    "command reply: refused, not admitted",
    "command reply: refused, ticket required",
    "command reply: refused, bad request",
    "command reply: refused, identity not current",
    "command reply: refused, no room",
    "command reply: unavailable",
];

/// A length over `1..=max`, with `max` and 1 each drawn outright.
fn drawn_nonempty_length(tc: &TestCase, max: usize) -> usize {
    match tc.draw(gs::integers::<u8>().max_value(3)) {
        0 => max,
        1 => 1,
        _ => drawn_length(tc, max).max(1),
    }
}

/// Characters of one to four UTF-8 bytes each, for multi-byte stage ids.
const MIXED_WIDTH_CHARACTERS: [char; 6] = ['a', 'é', 'ß', '中', '🦀', '€'];

/// A stage id over the bounded text field's whole domain: printable ASCII
/// up to the byte limit (the limit drawn outright from a seed so it varies
/// by position), any Unicode text cut back to the byte limit on a
/// character boundary, or characters of mixed UTF-8 widths filled to as
/// close to the limit as a whole character allows.
fn drawn_stage_id(tc: &TestCase) -> String {
    match tc.draw(gs::integers::<u8>().max_value(2)) {
        0 => {
            let len = drawn_length(tc, MAX_STAGE_ID_BYTES);
            seeded_bytes(tc.draw(gs::integers::<u64>()), len)
                .into_iter()
                .map(|byte| char::from(b'!' + byte % 94))
                .collect()
        }
        1 => within_stage_id_bytes(tc.draw(gs::text().max_size(MAX_STAGE_ID_BYTES))),
        _ => within_stage_id_bytes(
            seeded_bytes(tc.draw(gs::integers::<u64>()), MAX_STAGE_ID_BYTES)
                .into_iter()
                .map(|byte| {
                    MIXED_WIDTH_CHARACTERS[usize::from(byte) % MIXED_WIDTH_CHARACTERS.len()]
                })
                .collect(),
        ),
    }
}

/// The longest prefix of `text` whose UTF-8 fits the stage id's byte limit.
fn within_stage_id_bytes(text: String) -> String {
    let mut used = 0;
    text.chars()
        .take_while(|character| {
            used += character.len_utf8();
            used <= MAX_STAGE_ID_BYTES
        })
        .collect()
}

/// One command message over its whole domain, for `session`.
pub(crate) fn drawn_command_message(tc: &TestCase, session: SessionRef) -> LinkMessage {
    let request_id = RequestId(tc.draw(gs::integers::<u64>()));
    match tc.draw(gs::integers::<u8>().max_value(2)) {
        0 => LinkMessage::CommandCall(CommandCall {
            request_id,
            session,
            kind: tc.draw(gs::sampled_from(COMMAND_CALL_KINDS.to_vec())),
            arguments: CommandArguments::new(varied_bytes(
                tc,
                drawn_nonempty_length(tc, COMMAND_INLINE_MAX_BYTES),
            ))
            .unwrap(),
        }),
        1 => LinkMessage::CommandPiece(CommandPiece {
            request_id,
            session,
            stage_id: drawn_stage_id(tc),
            stage_seq: tc.draw(gs::integers::<u32>()),
            payload: StagePieceBytes::new(varied_bytes(
                tc,
                drawn_nonempty_length(tc, STAGE_PIECE_MAX_BYTES),
            ))
            .unwrap(),
        }),
        _ => LinkMessage::CommandReply(CommandReply {
            request_id,
            outcome: match tc
                .draw(gs::integers::<usize>().max_value(COMMAND_REFUSAL_REASONS.len() + 1))
            {
                0 => CommandWireOutcome::Unavailable,
                1 => CommandWireOutcome::Answered(
                    RouterReply::new(varied_bytes(
                        tc,
                        drawn_nonempty_length(tc, MAX_ROUTER_FRAME_BYTES),
                    ))
                    .unwrap(),
                ),
                index => CommandWireOutcome::Refused(COMMAND_REFUSAL_REASONS[index - 2]),
            },
        }),
    }
}

/// The reach labels one round-tripped command message proves; empty for
/// any other message.
pub(crate) fn command_frame_labels(message: &LinkMessage) -> Vec<&'static str> {
    match message {
        LinkMessage::CommandCall(call) => {
            let mut labels = vec![match call.kind {
                CommandCallKind::Submit => "command call: submit",
                CommandCallKind::Interrupt => "command call: interrupt",
                CommandCallKind::Status => "command call: status",
                CommandCallKind::StageBegin => "command call: stage begin",
                CommandCallKind::StageFinalize => "command call: stage finalize",
                CommandCallKind::StageCancel => "command call: stage cancel",
                CommandCallKind::BodyRange => "command call: body range",
                CommandCallKind::AccountSwitch => "command call: account switch",
                CommandCallKind::SettingsChange => "command call: settings change",
            }];
            let arguments = call.arguments.as_bytes();
            if arguments.len() == COMMAND_INLINE_MAX_BYTES && is_varied(arguments) {
                labels.push("command call arguments of varied bytes at the 384 KiB inline bound");
            }
            if arguments.len() == 1 {
                labels.push("command call arguments of one byte");
            }
            labels
        }
        LinkMessage::CommandPiece(piece) => {
            let mut labels = vec!["command piece"];
            let payload = piece.payload.as_bytes();
            if payload.len() == STAGE_PIECE_MAX_BYTES && is_varied(payload) {
                labels.push("stage piece of varied bytes at the 16 KiB piece size");
            }
            if piece.stage_id.len() == MAX_STAGE_ID_BYTES && is_varied(piece.stage_id.as_bytes()) {
                labels.push("stage id of varied characters at its byte limit");
            }
            if !piece.stage_id.is_ascii() {
                labels.push("stage id with multi-byte UTF-8 characters");
            }
            labels
        }
        LinkMessage::CommandReply(reply) => match &reply.outcome {
            CommandWireOutcome::Answered(router_reply) => {
                let mut labels = vec!["command reply: answered"];
                if router_reply.len() == MAX_ROUTER_FRAME_BYTES
                    && is_varied(router_reply.as_bytes())
                {
                    labels.push("command reply: answered with a reply at the 512 KiB limit");
                }
                labels
            }
            CommandWireOutcome::Refused(reason) => vec![match reason {
                CommandRefusalReason::NotAdmitted => "command reply: refused, not admitted",
                CommandRefusalReason::TicketRequired => "command reply: refused, ticket required",
                CommandRefusalReason::BadRequest => "command reply: refused, bad request",
                CommandRefusalReason::IdentityNotCurrent => {
                    "command reply: refused, identity not current"
                }
                CommandRefusalReason::NoRoom => "command reply: refused, no room",
            }],
            CommandWireOutcome::Unavailable => vec!["command reply: unavailable"],
        },
        _ => Vec::new(),
    }
}
