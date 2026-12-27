//! The command request the daemon completes, the piece request it builds,
//! the tool each call kind goes to and the outcome each Router answer is.

use agentstudio_link_wire::wire_limits::MAX_ROUTER_FRAME_BYTES;
use agentstudio_link_wire::{RequestId, RouterReply, StagePieceBytes};

use super::*;

fn session() -> SessionRef {
    SessionRef {
        session_id: "session-1".to_owned(),
        history: 4,
    }
}

fn arguments(json: &str) -> CommandArguments {
    CommandArguments::new(json.as_bytes().to_vec()).unwrap()
}

fn piece(payload: &[u8]) -> CommandPiece {
    CommandPiece {
        request_id: RequestId(9),
        session: session(),
        stage_id: "stage-1".to_owned(),
        stage_seq: 2,
        payload: StagePieceBytes::new(payload.to_vec()).unwrap(),
    }
}

#[test]
fn a_command_request_gets_the_daemons_address_and_version_and_keeps_every_caller_field() {
    // Arrange: a caller field the daemon has never heard of, nested.
    let sent = arguments(
        r#"{"requestId":"r-1","action":{"kind":"interruptTurn","turnId":"t"},"futureField":[1,{"x":null}]}"#,
    );

    // Act
    let request = command_request(&sent, "machine-a", &session()).unwrap();

    // Assert
    assert_eq!(
        request,
        serde_json::json!({
            "requestId": "r-1",
            "action": { "kind": "interruptTurn", "turnId": "t" },
            "futureField": [1, { "x": null }],
            "address": {
                "machineId": "machine-a",
                "sessionId": "session-1",
                "attachmentGeneration": 4,
            },
            "readVersion": READ_CONTRACT_VERSION,
        })
    );
}

#[test]
fn a_command_request_naming_a_daemon_owned_field_is_refused() {
    let with_address = arguments(r#"{"address":{"machineId":"other"}}"#);
    let with_version = arguments(r#"{"readVersion":9,"requestId":"r"}"#);

    assert_eq!(
        command_request(&with_address, "machine-a", &session()),
        Err(CallRefusal::OwnedField)
    );
    assert_eq!(
        command_request(&with_version, "machine-a", &session()),
        Err(CallRefusal::OwnedField)
    );
}

#[test]
fn command_arguments_that_are_not_a_json_object_are_refused() {
    for json in ["[1,2]", "\"text\"", "{not json", "7"] {
        assert_eq!(
            command_request(&arguments(json), "machine-a", &session()),
            Err(CallRefusal::NotAnObject),
            "{json}"
        );
    }
}

#[test]
fn every_call_kind_goes_to_its_router_tool() {
    let expected = [
        (CommandCallKind::Submit, "session_command_submit"),
        (CommandCallKind::Interrupt, "session_command_submit"),
        (CommandCallKind::Status, "session_command_status"),
        (CommandCallKind::StageBegin, "session_command_stage_begin"),
        (
            CommandCallKind::StageFinalize,
            "session_command_stage_finalize",
        ),
        (CommandCallKind::StageCancel, "session_command_stage_cancel"),
        (CommandCallKind::SettingsChange, "session_settings_change"),
        (CommandCallKind::BodyRange, "session_command_body_range"),
    ];

    for (kind, name) in expected {
        assert_eq!(command_tool(kind).name(), name, "{kind:?}");
    }
    assert_eq!(
        RouterCommandTool::StageAppend.name(),
        "session_command_stage_append"
    );
}

#[test]
fn a_finalize_or_cancel_names_its_stage() {
    assert_eq!(
        named_stage(&arguments(r#"{"stageId":"stage-7","requestId":"r"}"#)),
        Some("stage-7".to_owned())
    );
    assert_eq!(named_stage(&arguments(r#"{"requestId":"r"}"#)), None);
}

#[test]
fn a_piece_request_carries_its_stage_offset_and_text() {
    // Act
    let request = piece_request(&piece("héllo".as_bytes()), 32_768, "machine-a", &session());

    // Assert
    assert_eq!(
        request,
        Ok(serde_json::json!({
            "address": {
                "machineId": "machine-a",
                "sessionId": "session-1",
                "attachmentGeneration": 4,
            },
            "readVersion": READ_CONTRACT_VERSION,
            "stageId": "stage-1",
            "offset": 32_768,
            "piece": "héllo",
        }))
    );
}

#[test]
fn a_piece_that_is_not_utf8_text_is_refused() {
    // A piece cut inside a multi-byte character is not text on its own.
    let cut = &"é".as_bytes()[..1];

    assert_eq!(
        piece_request(&piece(cut), 0, "machine-a", &session()),
        Err(PieceRefusal::NotText)
    );
}

#[test]
fn a_router_reply_is_answered_with_its_exact_bytes_a_recorded_refusal_included() {
    let receipt = r#"{"kind":"receipt", "z":1,"a":"é"}"#;
    let refusal = r#"{"kind":"refused","reason":"sessionBusy"}"#;

    assert_eq!(
        reply_outcome(receipt),
        CommandWireOutcome::Answered(RouterReply::new(receipt.as_bytes().to_vec()).unwrap())
    );
    assert_eq!(
        reply_outcome(refusal),
        CommandWireOutcome::Answered(RouterReply::new(refusal.as_bytes().to_vec()).unwrap())
    );
}

#[test]
fn a_reply_the_link_cannot_carry_is_unavailable() {
    let at_limit = format!("\"{}\"", "a".repeat(MAX_ROUTER_FRAME_BYTES - 2));
    let over_limit = format!("\"{}\"", "a".repeat(MAX_ROUTER_FRAME_BYTES - 1));

    assert!(matches!(
        reply_outcome(&at_limit),
        CommandWireOutcome::Answered(_)
    ));
    assert_eq!(reply_outcome(&over_limit), CommandWireOutcome::Unavailable);
    assert_eq!(reply_outcome(""), CommandWireOutcome::Unavailable);
}

#[test]
fn every_call_error_leaves_the_commands_fate_unknown() {
    let errors = [
        RouterCallError::Unreachable("refused".to_owned()),
        RouterCallError::HttpStatus(500),
        RouterCallError::MalformedReply("no structured result"),
        RouterCallError::StreamBroken("reset".to_owned()),
    ];

    for error in errors {
        let named = format!("{error:?}");
        assert_eq!(
            command_outcome(Err(error)),
            CommandWireOutcome::Unavailable,
            "{named}"
        );
    }
}
