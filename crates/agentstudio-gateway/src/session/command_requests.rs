//! Reading a driving call's Router request (M4, gw/DEL-05): the screen sends the Router's own
//! command request without the address and read version the daemon owns. The gateway reads
//! only what it must act on (R5): the request's lasting id, whether it is a prompt and its
//! text (to send it in pieces when it is too large for one call, R50, and to give it back to the
//! composer, R44), whether it is a stop (rank 1, R49), and a digest that tells a harmless repeat
//! from a conflicting one (R42). Everything else goes up as the screen wrote it.

use std::hash::{DefaultHasher, Hash, Hasher};

use agentstudio_gateway_contract::session_command_wire::{
    CommandNotTakenReason, SessionCommandOutcome, SessionCommandResult,
};
use serde_json::{Map, Value, json};
use uuid::Uuid;

/// Fields the daemon supplies; a request naming one is refused.
const DAEMON_OWNED_FIELDS: [&str; 2] = ["address", "readVersion"];

/// One driving call's request, read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DrivingRequest {
    /// The request's lasting id (its `requestId`).
    pub command_id: Uuid,
    pub kind: DrivingKind,
    /// The request as it goes up in one call.
    pub inline_arguments: Vec<u8>,
    /// A digest of the whole request: the same id with another request is refused.
    pub fingerprint: u64,
}

/// What a request asks for, as far as the gateway acts on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DrivingKind {
    /// A prompt by one of the three verbs or queued (R64–R66, R74).
    Prompt(PromptRequest),
    /// A stop for the named turn (R68).
    Interrupt,
    /// Anything else the Router takes: a queue change, rename, fork.
    Other,
}

/// A prompt's text and how a staged body names its verb and settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptRequest {
    /// Only text can return to the composer (R44).
    pub text: Option<String>,
    pub staged_body: StagedPromptBody,
    /// The staged verb the action becomes (`auto`, `explicitStart`, `explicitSteer`, `queue`).
    pub staged_verb: Value,
    pub settings: Value,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StagedPromptBody {
    PlainText(String),
    StructuredParts(String),
}

impl StagedPromptBody {
    pub fn content(&self) -> &str {
        match self {
            Self::PlainText(body) | Self::StructuredParts(body) => body,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PromptDelivery {
    Inline,
    Staged,
}

impl PromptRequest {
    pub(crate) fn delivery(
        &self,
        request_bytes: usize,
        allow_structured_staging: bool,
    ) -> Result<PromptDelivery, CommandNotTakenReason> {
        if matches!(self.staged_body, StagedPromptBody::StructuredParts(_))
            && !allow_structured_staging
        {
            return Err(CommandNotTakenReason::BadRequest);
        }
        if request_bytes <= agentstudio_link_wire::wire_limits::COMMAND_INLINE_MAX_BYTES {
            Ok(PromptDelivery::Inline)
        } else {
            Ok(PromptDelivery::Staged)
        }
    }
}

/// Why a request is not one the gateway can send.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DrivingRequestRefusal {
    #[error("the request has no requestId that is a lowercase UUID")]
    NoRequestId,
    #[error("the request names a field the daemon owns")]
    OwnedField,
    #[error("the request has no action the Router names")]
    NoAction,
    #[error("the prompt parts are missing or malformed")]
    InvalidParts,
}

/// The answer to a driving call the gateway did not take: nothing was saved or sent.
pub fn not_taken(command_id: &str, reason: CommandNotTakenReason) -> SessionCommandResult {
    SessionCommandResult {
        command_id: command_id.to_owned(),
        outcome: SessionCommandOutcome::NotTaken { reason },
        returned_text: None,
        router_reply: None,
    }
}

/// The id a request names, as written, for an answer to a request that was not taken.
pub fn named_command_id(request: &Map<String, Value>) -> &str {
    request
        .get("requestId")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// A command id as the screen writes it: a canonical lowercase UUID.
pub fn parse_command_id(text: &str) -> Option<Uuid> {
    Uuid::parse_str(text)
        .ok()
        .filter(|uuid| uuid.hyphenated().to_string() == text)
}

fn digest(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

fn refuse_owned_fields(request: &Map<String, Value>) -> Result<(), DrivingRequestRefusal> {
    if DAEMON_OWNED_FIELDS
        .iter()
        .any(|owned| request.contains_key(*owned))
    {
        return Err(DrivingRequestRefusal::OwnedField);
    }
    Ok(())
}

/// Reads a command request (`session_command_submit`, `session_command_interrupt`).
pub fn read_command_request(
    request: &Map<String, Value>,
) -> Result<DrivingRequest, DrivingRequestRefusal> {
    refuse_owned_fields(request)?;
    let command_id = request
        .get("requestId")
        .and_then(Value::as_str)
        .and_then(parse_command_id)
        .ok_or(DrivingRequestRefusal::NoRequestId)?;
    let action = request
        .get("action")
        .and_then(Value::as_object)
        .ok_or(DrivingRequestRefusal::NoAction)?;
    let kind = match action.get("kind").and_then(Value::as_str) {
        Some("interruptTurn") => DrivingKind::Interrupt,
        Some(verb @ ("autoPrompt" | "explicitStart" | "explicitSteer" | "queuePrompt")) => {
            DrivingKind::Prompt(prompt_request(verb, action)?)
        }
        Some(_) => DrivingKind::Other,
        None => return Err(DrivingRequestRefusal::NoAction),
    };
    let inline_arguments = serde_json::to_vec(request).unwrap_or_default();
    Ok(DrivingRequest {
        command_id,
        kind,
        fingerprint: digest(&inline_arguments),
        inline_arguments,
    })
}

/// Reads a body range read's request under the id the screen made for it.
pub fn read_body_range_request(
    command_id: &str,
    request: &Map<String, Value>,
) -> Result<DrivingRequest, DrivingRequestRefusal> {
    refuse_owned_fields(request)?;
    let command_id = parse_command_id(command_id).ok_or(DrivingRequestRefusal::NoRequestId)?;
    let inline_arguments = serde_json::to_vec(request).unwrap_or_default();
    Ok(DrivingRequest {
        command_id,
        kind: DrivingKind::Other,
        fingerprint: digest(&inline_arguments),
        inline_arguments,
    })
}

fn prompt_request(
    verb: &str,
    action: &Map<String, Value>,
) -> Result<PromptRequest, DrivingRequestRefusal> {
    let parts = action
        .get("parts")
        .and_then(Value::as_array)
        .ok_or(DrivingRequestRefusal::InvalidParts)?;
    let mut text = None;
    let mut structured = false;
    for part in parts {
        match part.get("kind").and_then(Value::as_str) {
            Some("text") => {
                let value = part
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or(DrivingRequestRefusal::InvalidParts)?;
                text.get_or_insert_with(String::new).push_str(value);
            }
            Some(_) => structured = true,
            None => return Err(DrivingRequestRefusal::InvalidParts),
        }
    }
    let staged_body = if structured {
        StagedPromptBody::StructuredParts(
            serde_json::to_string(parts).map_err(|_| DrivingRequestRefusal::InvalidParts)?,
        )
    } else {
        StagedPromptBody::PlainText(text.clone().unwrap_or_default())
    };
    let staged_verb = match verb {
        "explicitStart" => json!({
            "kind": "explicitStart",
            "expectedIdleState": action.get("expectedIdleState").cloned().unwrap_or(Value::Null),
        }),
        "explicitSteer" => json!({
            "kind": "explicitSteer",
            "targetTurnId": action.get("targetTurnId").cloned().unwrap_or(Value::Null),
        }),
        "queuePrompt" => json!({ "kind": "queue" }),
        _ => json!({ "kind": "auto" }),
    };
    Ok(PromptRequest {
        text,
        staged_body,
        staged_verb,
        settings: action.get("settings").cloned().unwrap_or_else(|| json!({})),
    })
}

/// The status question for `command_id`: the Router's request without its address.
pub fn status_arguments(command_id: Uuid) -> Vec<u8> {
    serde_json::to_vec(&json!({ "requestId": command_id.hyphenated().to_string() }))
        .unwrap_or_default()
}

/// A stage's own call (finalize, cancel): it names only the stage.
pub fn stage_arguments(stage_id: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({ "stageId": stage_id })).unwrap_or_default()
}

/// The manifest a staged prompt begins with (R60, D18): everything its receipt will name, with
/// the body's length and SHA-256 so the Router verifies it whole at finalize.
pub fn stage_manifest(request: &Map<String, Value>, prompt: &PromptRequest) -> Vec<u8> {
    let body = prompt.staged_body.content();
    let (media_type, name, is_text) = match &prompt.staged_body {
        StagedPromptBody::PlainText(_) => ("text/plain", "prompt.txt", true),
        StagedPromptBody::StructuredParts(_) => (
            "application/vnd.switchboard.prompt+json",
            "prompt-parts.json",
            false,
        ),
    };
    let mut manifest = Map::new();
    for carried in ["requestId", "displayAlias", "senderSequence", "expiresAtMs"] {
        if let Some(value) = request.get(carried) {
            manifest.insert(carried.to_owned(), value.clone());
        }
    }
    manifest.insert("verb".to_owned(), prompt.staged_verb.clone());
    manifest.insert("settings".to_owned(), prompt.settings.clone());
    manifest.insert("encodedLen".to_owned(), json!(body.len()));
    manifest.insert("sha256Hex".to_owned(), json!(sha256_hex(body.as_bytes())));
    manifest.insert("mediaType".to_owned(), json!(media_type));
    manifest.insert("name".to_owned(), json!(name));
    manifest.insert("isText".to_owned(), json!(is_text));
    serde_json::to_vec(&manifest).unwrap_or_default()
}

/// Lowercase hex SHA-256, as the Router names a staged body's hash.
pub fn sha256_hex(bytes: &[u8]) -> String {
    aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, bytes)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
#[path = "command_requests_test.rs"]
mod tests;

#[cfg(test)]
#[path = "command_requests_hegel_test.rs"]
mod hegel_tests;
