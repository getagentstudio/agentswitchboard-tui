//! Pinned command-message cases: the rank each kind travels in (R49), the
//! bounds refused on construction and at the frame boundary (A19, R50), and
//! a kind, refusal or outcome code the wire does not name. The generated
//! round trip over the whole domain is in `wire_frame_round_trip_test.rs`.

use super::*;
use crate::wire_frame_decoder::{FramingError, LinkFrameDecoder};
use crate::wire_frame_encoder::encode_link_frame;
use crate::wire_limits::LENGTH_PREFIX_BYTES;
use crate::wire_messages::{
    CommandCall, CommandPiece, CommandReply, ConnectionNumber, LinkFrame, LinkMessage, RequestId,
    SessionRef, WireVersion,
};

fn session() -> SessionRef {
    SessionRef {
        session_id: "s".to_owned(),
        history: 7,
    }
}

fn frame(message: LinkMessage) -> LinkFrame {
    LinkFrame {
        version: WireVersion(1),
        connection: ConnectionNumber(3),
        message,
    }
}

fn call(kind: CommandCallKind, arguments_len: usize) -> LinkFrame {
    frame(LinkMessage::CommandCall(CommandCall {
        request_id: RequestId(11),
        session: session(),
        kind,
        arguments: CommandArguments::new(vec![0x5A; arguments_len]).unwrap(),
    }))
}

fn piece(len: usize) -> LinkFrame {
    frame(LinkMessage::CommandPiece(CommandPiece {
        request_id: RequestId(12),
        session: session(),
        stage_id: "stage-1".to_owned(),
        stage_seq: 4,
        payload: StagePieceBytes::new(vec![0xC3; len]).unwrap(),
    }))
}

fn decode_all(bytes: &[u8]) -> Result<Vec<LinkFrame>, FramingError> {
    let mut decoder = LinkFrameDecoder::new();
    let frames = decoder.feed(bytes)?;
    decoder.finish()?;
    Ok(frames)
}

/// Rewrites the length prefix after the body was changed by hand.
fn fix_prefix(encoded: &mut [u8]) {
    let body_len = u32::try_from(encoded.len() - LENGTH_PREFIX_BYTES).unwrap();
    encoded[..LENGTH_PREFIX_BYTES].copy_from_slice(&body_len.to_be_bytes());
}

/// Where a command call's kind byte sits for the one-byte session id `s`:
/// prefix, envelope length, version, connection, tag, request id, session
/// id length and text, history.
const CALL_KIND_OFFSET: usize = 4 + 2 + 2 + 8 + 1 + 8 + 2 + 1 + 8;

#[test]
fn account_switch_wire_code_requires_version_three() {
    for version in [1, 2, 3] {
        let mut sent = call(CommandCallKind::Submit, 2);
        sent.version = WireVersion(version);
        let mut bytes = encode_link_frame(&sent).unwrap();
        bytes[CALL_KIND_OFFSET] = 9;
        let decoded = decode_all(&bytes);
        if version < 3 {
            assert!(decoded.is_err());
        } else {
            let frames = decoded.expect("v3 must recognize account switch code 9");
            assert_eq!(encode_link_frame(&frames[0]).unwrap(), bytes);
        }
    }
}

#[test]
fn interrupt_and_status_travel_in_rank_one_ahead_of_commands_and_pieces() {
    let urgent = [CommandKind::Interrupt, CommandKind::Status];
    let normal = [
        CommandKind::Submit,
        CommandKind::StageBegin,
        CommandKind::StageFinalize,
        CommandKind::StageCancel,
        CommandKind::BodyRange,
        CommandKind::SettingsChange,
        CommandKind::AccountSwitch,
    ];
    for kind in urgent {
        assert_eq!(kind.priority(), CommandPriority::Urgent, "{kind:?}");
    }
    for kind in normal {
        assert_eq!(kind.priority(), CommandPriority::Normal, "{kind:?}");
    }
    assert_eq!(
        CommandKind::StagePiece.priority(),
        CommandPriority::UploadPiece
    );
    assert!(CommandPriority::Urgent < CommandPriority::Normal);
    assert!(CommandPriority::Normal < CommandPriority::UploadPiece);
}

#[test]
fn every_call_kind_maps_to_its_command_kind_and_round_trips() {
    for kind in COMMAND_CALL_KINDS {
        assert_ne!(CommandKind::from(kind), CommandKind::StagePiece);
        let mut sent = call(kind, 3);
        sent.version = kind.min_wire_version();
        assert_eq!(
            decode_all(&encode_link_frame(&sent).unwrap()).unwrap(),
            vec![sent]
        );
    }
}

#[test]
fn arguments_and_pieces_are_refused_empty_or_over_their_bound() {
    assert!(CommandArguments::new(Vec::new()).is_none());
    assert!(CommandArguments::new(vec![1; COMMAND_INLINE_MAX_BYTES]).is_some());
    assert!(CommandArguments::new(vec![1; COMMAND_INLINE_MAX_BYTES + 1]).is_none());
    assert!(StagePieceBytes::new(Vec::new()).is_none());
    assert!(StagePieceBytes::new(vec![1; STAGE_PIECE_MAX_BYTES]).is_some());
    assert!(StagePieceBytes::new(vec![1; STAGE_PIECE_MAX_BYTES + 1]).is_none());
}

#[test]
fn a_command_one_byte_over_the_inline_bound_is_refused_at_the_frame_boundary() {
    let mut encoded =
        encode_link_frame(&call(CommandCallKind::Submit, COMMAND_INLINE_MAX_BYTES)).unwrap();
    assert_eq!(
        decode_all(&encoded).unwrap(),
        vec![call(CommandCallKind::Submit, COMMAND_INLINE_MAX_BYTES)]
    );
    encoded.push(0x5A);
    fix_prefix(&mut encoded);
    assert_eq!(
        decode_all(&encoded).unwrap_err(),
        FramingError::OversizedCommand {
            len: COMMAND_INLINE_MAX_BYTES + 1
        }
    );
}

#[test]
fn a_piece_one_byte_over_16_kib_is_refused_at_the_frame_boundary() {
    let mut encoded = encode_link_frame(&piece(STAGE_PIECE_MAX_BYTES)).unwrap();
    assert_eq!(
        decode_all(&encoded).unwrap(),
        vec![piece(STAGE_PIECE_MAX_BYTES)]
    );
    encoded.push(0xC3);
    fix_prefix(&mut encoded);
    assert_eq!(
        decode_all(&encoded).unwrap_err(),
        FramingError::OversizedStagePiece {
            len: STAGE_PIECE_MAX_BYTES + 1
        }
    );
}

#[test]
fn a_command_kind_code_the_wire_does_not_name_is_refused() {
    let encoded = encode_link_frame(&call(CommandCallKind::Status, 2)).unwrap();
    assert_eq!(encoded[CALL_KIND_OFFSET], 3, "the status kind byte");
    for unnamed in [0u8, 8, 9, 0xFF] {
        let mut tampered = encoded.clone();
        tampered[CALL_KIND_OFFSET] = unnamed;
        assert_eq!(
            decode_all(&tampered).unwrap_err(),
            FramingError::MalformedEnvelope("unknown command kind"),
            "kind code {unnamed}"
        );
    }
}

#[test]
fn a_call_or_piece_with_no_bytes_after_the_envelope_is_malformed() {
    let mut encoded = encode_link_frame(&call(CommandCallKind::Submit, 1)).unwrap();
    encoded.pop();
    fix_prefix(&mut encoded);
    assert_eq!(
        decode_all(&encoded).unwrap_err(),
        FramingError::MalformedEnvelope("a command call with no arguments")
    );
    let mut encoded = encode_link_frame(&piece(1)).unwrap();
    encoded.pop();
    fix_prefix(&mut encoded);
    assert_eq!(
        decode_all(&encoded).unwrap_err(),
        FramingError::MalformedEnvelope("an empty stage piece")
    );
}

#[test]
fn a_reply_carries_router_bytes_only_when_answered() {
    for outcome in [
        CommandWireOutcome::Unavailable,
        CommandWireOutcome::Refused(CommandRefusalReason::NoRoom),
    ] {
        let sent = frame(LinkMessage::CommandReply(CommandReply {
            request_id: RequestId(5),
            outcome,
        }));
        let mut encoded = encode_link_frame(&sent).unwrap();
        assert_eq!(decode_all(&encoded).unwrap(), vec![sent]);
        encoded.push(1);
        fix_prefix(&mut encoded);
        assert_eq!(
            decode_all(&encoded).unwrap_err(),
            FramingError::MalformedEnvelope("router bytes on a command reply without an answer")
        );
    }
}

#[test]
fn a_reply_outcome_or_refusal_code_the_wire_does_not_name_is_refused() {
    let sent = frame(LinkMessage::CommandReply(CommandReply {
        request_id: RequestId(5),
        outcome: CommandWireOutcome::Refused(CommandRefusalReason::NotAdmitted),
    }));
    let encoded = encode_link_frame(&sent).unwrap();
    // The outcome then the reason are the envelope's last two bytes.
    let reason_at = encoded.len() - 1;
    let outcome_at = encoded.len() - 2;
    let mut unnamed_reason = encoded.clone();
    unnamed_reason[reason_at] = 6;
    assert_eq!(
        decode_all(&unnamed_reason).unwrap_err(),
        FramingError::MalformedEnvelope("unknown command refusal")
    );
    let mut unnamed_outcome = encoded;
    unnamed_outcome[outcome_at] = 4;
    assert_eq!(
        decode_all(&unnamed_outcome).unwrap_err(),
        FramingError::MalformedEnvelope("unknown command outcome")
    );
}
