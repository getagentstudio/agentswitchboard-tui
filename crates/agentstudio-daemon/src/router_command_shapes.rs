//! Turning a link command call or stage piece into the Router's own command
//! request, and the Router's reply back into the link's command outcome (M4,
//! gw/DEL-05: R42, R50, R5).
//!
//! The daemon supplies only what it owns: the address (its machine and the
//! session the link admitted) and the read-contract version. Every other
//! field is the caller's and goes on exactly as sent; the Router checks it.
//! The arguments stay a JSON object here: the pinned Router calls crate
//! predates the command requests, so the daemon never decodes them into a
//! typed request.
//!
//! The Router's reply is handed on as its own bytes, its recorded refusals
//! included; only a call whose fate the daemon cannot know becomes
//! "unavailable".

use agentstudio_link_wire::{
    CommandArguments, CommandCallKind, CommandPiece, CommandWireOutcome, RouterReply, SessionRef,
};

use crate::router_call_shapes::{CallRefusal, READ_CONTRACT_VERSION, read_address};
use crate::router_http_client::{RouterCallError, RouterCommandTool, ToolReply};

/// The fields the daemon supplies to every command request.
const DAEMON_OWNED_FIELDS: [&str; 2] = ["address", "readVersion"];

/// Why a stage piece is not a Router append the daemon makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PieceRefusal {
    #[error("the piece is not UTF-8 text")]
    NotText,
}

/// The Router tool a link command call goes to. An interrupt is a command
/// request whose action is `interruptTurn`, so it is a submit.
pub fn command_tool(kind: CommandCallKind) -> RouterCommandTool {
    match kind {
        CommandCallKind::Submit | CommandCallKind::Interrupt => RouterCommandTool::Submit,
        CommandCallKind::Status => RouterCommandTool::Status,
        CommandCallKind::StageBegin => RouterCommandTool::StageBegin,
        CommandCallKind::StageFinalize => RouterCommandTool::StageFinalize,
        CommandCallKind::StageCancel => RouterCommandTool::StageCancel,
        CommandCallKind::SettingsChange => RouterCommandTool::SettingsChange,
        CommandCallKind::AccountSwitch => RouterCommandTool::AccountSwitch,
        CommandCallKind::BodyRange => RouterCommandTool::BodyRange,
    }
}

/// Completes the link's arguments into the Router's command request for
/// `session` on `machine_id`, keeping every caller field as sent.
pub fn command_request(
    arguments: &CommandArguments,
    machine_id: &str,
    session: &SessionRef,
) -> Result<serde_json::Value, CallRefusal> {
    let mut object: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(arguments.as_bytes()).map_err(|_| CallRefusal::NotAnObject)?;
    if DAEMON_OWNED_FIELDS
        .iter()
        .any(|owned| object.contains_key(*owned))
    {
        return Err(CallRefusal::OwnedField);
    }
    object.insert("address".into(), read_address(machine_id, session));
    object.insert("readVersion".into(), READ_CONTRACT_VERSION.into());
    Ok(serde_json::Value::Object(object))
}

/// The stage a finalize or cancel call's arguments name, if they name one.
pub fn named_stage(arguments: &CommandArguments) -> Option<String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Named {
        stage_id: String,
    }
    serde_json::from_slice::<Named>(arguments.as_bytes())
        .ok()
        .map(|named| named.stage_id)
}

/// The Router's append request for one piece at its exact byte `offset`.
pub fn piece_request(
    piece: &CommandPiece,
    offset: u64,
    machine_id: &str,
    session: &SessionRef,
) -> Result<serde_json::Value, PieceRefusal> {
    let text = std::str::from_utf8(piece.payload.as_bytes()).map_err(|_| PieceRefusal::NotText)?;
    Ok(serde_json::json!({
        "address": read_address(machine_id, session),
        "readVersion": READ_CONTRACT_VERSION,
        "stageId": piece.stage_id,
        "offset": offset,
        "piece": text,
    }))
}

/// The link's outcome for one Router command call. Every call error leaves
/// the command's fate unknown, so it is "unavailable", never a refusal.
pub fn command_outcome(reply: Result<ToolReply, RouterCallError>) -> CommandWireOutcome {
    match reply {
        Ok(reply) => reply_outcome(reply.as_str()),
        Err(
            RouterCallError::Unreachable(_)
            | RouterCallError::HttpStatus(_)
            | RouterCallError::MalformedReply(_)
            | RouterCallError::StreamBroken(_),
        ) => CommandWireOutcome::Unavailable,
    }
}

/// The link's outcome for the Router's structured content: its exact bytes,
/// or "unavailable" when they are empty or over `MAX_ROUTER_FRAME_BYTES`,
/// which the link cannot carry in one frame and never cuts (R5).
pub fn reply_outcome(structured_content: &str) -> CommandWireOutcome {
    RouterReply::new(structured_content.as_bytes().to_vec()).map_or(
        CommandWireOutcome::Unavailable,
        CommandWireOutcome::Answered,
    )
}

#[cfg(test)]
#[path = "router_command_shapes_test.rs"]
mod tests;
