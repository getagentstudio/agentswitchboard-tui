//! The driving tools (M4, gw/DEL-05): the screen drives a session through the gateway, which
//! sends each command up the link once and answers within the call bound (A17, R42–R44, R49,
//! R50).
//!
//! - `session_command_submit`: a prompt (start, steer, queue), a queue change, rename or fork,
//!   as the Router's command request without the address and read version the daemon owns. A
//!   prompt too large to go inline is sent in pieces by the gateway itself.
//! - `session_command_interrupt`: a stop for the named turn; it goes first (rank 1) and
//!   cancels the session's prompts still being sent in pieces.
//! - `session_command_status`: "what happened to this command?" for one whose fate is
//!   unknown; a question, never a send.
//! - `session_command_body_range`: a read of part of a large message body.
//!
//! Every call answers within the call bound with where the command stands. The Router's own
//! answer, when it gave one, rides along as `routerReply`; the prompt's text comes back as
//! `returnedText` when it is refused, not admitted, cancelled, or still unknown at the bound.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::session_contract::SessionRef;

/// A submit that can wait for a provider response before returning its receipt.
pub fn is_long_session_command(request: &Map<String, Value>) -> bool {
    matches!(
        request
            .get("action")
            .and_then(|action| action.get("kind"))
            .and_then(Value::as_str),
        Some(
            "compactSession"
                | "forkSession"
                | "closeSession"
                | "reopenSession"
                | "archiveSession"
                | "sideChat"
                | "closeSideChat"
        )
    )
}

pub fn valid_side_question(text: &str) -> bool {
    !text.trim().is_empty()
        && text.len() <= 32 * 1024
        && !text
            .bytes()
            .any(|byte| matches!(byte, 0..=8 | 11..=31 | 127))
}

pub fn valid_side_chat_id(id: &str) -> bool {
    !id.is_empty()
        && id.chars().count() <= 128
        && !id.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// The arguments of `session_command_submit` and `session_command_interrupt`.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionCommandArguments {
    /// The session the command drives.
    pub target: SessionRef,
    /// The Router's command request without `address` and `readVersion`. Its `requestId` (a
    /// UUID made once by the screen before it sends) is the command's lasting id: the same id
    /// with the same request is harmless, with another request is refused.
    pub request: Map<String, Value>,
}

/// The arguments of `session_command_status`.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionCommandStatusArguments {
    pub target: SessionRef,
    /// The command's lasting id, as its request named it.
    pub command_id: String,
}

/// The arguments of `session_command_body_range`.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionBodyRangeArguments {
    pub target: SessionRef,
    /// A UUID the screen makes for this read, as for a command.
    pub command_id: String,
    /// The Router's body range request without `address` and `readVersion`.
    pub request: Map<String, Value>,
}

/// Where one command stands when its call answers.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionCommandResult {
    /// The command's lasting id.
    pub command_id: String,
    pub outcome: SessionCommandOutcome,
    /// The prompt's text for the composer (R44), when it is refused, not admitted, cancelled
    /// or still unknown at the call bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub returned_text: Option<String>,
    /// The Router's own answer, as it gave it, when it gave one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub router_reply: Option<Value>,
}

/// Where a command stands. The first five are final; the rest may still change, and only an
/// answer from the Router moves them: nothing is ever sent twice (R42).
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum SessionCommandOutcome {
    /// The Router saved it: its receipt's event number (a recorded refusal is a receipt too).
    OnRecord { receipt: u64 },
    /// The Router found no receipt and retired the request: never admitted afterwards (R43).
    NotAdmitted,
    /// Refused before the Router: no effect exists.
    Refused { reason: CommandRefusalCause },
    /// A prompt sent in pieces was cancelled before it was admitted (R49).
    Cancelled,
    /// A body range read the Router answered: its reply is `routerReply`.
    Read,
    /// Saved here and not yet sent: it goes once the link is up.
    Waiting,
    /// On the link, not yet answered.
    InFlight,
    /// A large prompt still being sent in pieces.
    Staging,
    /// Its fate is unknown ("may have happened"): ask its status.
    Unknown { cause: UnknownCommandCause },
    /// A status question is on the link.
    CheckingStatus,
    /// The Router cannot tell yet: ask again (R43).
    CannotTellYet,
    /// No answer to the status question: shown as unknown (R43).
    Unreachable,
    /// The gateway did not take the action; nothing was saved or sent.
    NotTaken { reason: CommandNotTakenReason },
    /// The gateway holds no command with this id.
    UnknownCommand,
}

/// Why a command was refused before the Router.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CommandRefusalCause {
    NotAdmitted,
    TicketRequired,
    BadRequest,
    IdentityNotCurrent,
    NoRoom,
}

/// Why a command's fate is unknown.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum UnknownCommandCause {
    /// The link dropped while it was on it.
    LinkDropped,
    /// Its call passed the 10 second bound unanswered (A17).
    CallBoundPassed,
    /// The daemon could not reach the Router.
    RouterUnavailable,
    /// A prompt in pieces stopped before it was admitted.
    StageAbandoned,
}

/// Why the gateway did not take an action.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CommandNotTakenReason {
    OlderRouter,
    /// The request is not a command request the gateway can send.
    BadRequest,
    /// The same id with a different request.
    ConflictingContent,
    /// The id already ended.
    AlreadySettled,
    /// Too many commands not yet ended.
    TooManyCommands,
    /// An empty prompt.
    EmptyPrompt,
    /// Too many prompts in pieces for this session (A18).
    TooManyStages,
    /// No room for this prompt (A34).
    NoRoom,
    /// The prompt is too large for one call yet too small to send in pieces.
    InlineSized,
}
