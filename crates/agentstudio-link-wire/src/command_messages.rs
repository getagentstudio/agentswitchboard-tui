//! The parts of the upward command messages (M4, gw/DEL-05: R42–R50, D18);
//! the messages themselves, `CommandCall`, `CommandPiece` and
//! `CommandReply`, sit with every other message in `wire_messages`. A
//! command and its Router arguments travel as bytes the link never opens
//! (R5); the wire names only what the link itself must act on: which call
//! this is, which session it drives, and its kind, so the link can put an
//! interrupt or a status question ahead of pages and prompt pieces (R49)
//! without reading the Router's JSON.

use crate::read_endings::RouterReply;
use crate::wire_limits::{COMMAND_INLINE_MAX_BYTES, STAGE_PIECE_MAX_BYTES};

/// The longest Router stage id a piece names.
pub const MAX_STAGE_ID_BYTES: usize = 128;

/// Every kind of upward command call, a staged prompt's pieces included.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CommandKind {
    /// A prompt sent inline (at most `COMMAND_INLINE_MAX_BYTES`).
    Submit,
    /// A stop for one named turn.
    Interrupt,
    /// "What happened to request X?" (R43, session-stream R62).
    Status,
    /// Opens a stage for a prompt sent in pieces; answered "staging".
    StageBegin,
    /// One piece of a staged prompt's body, at most 16 KiB.
    StagePiece,
    /// Ends a stage: the Router admits the prompt or refuses it.
    StageFinalize,
    /// Retires an open stage before it is admitted.
    StageCancel,
    /// A read of a range of a large message body.
    BodyRange,
    SettingsChange,
    AccountSwitch,
}

/// Where a command call goes in the upward order (R49): rank 1 first, then
/// ordinary commands, then prompt pieces, so a stop or a status question is
/// never behind an upload.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CommandPriority {
    /// Rank 1, with control: an interrupt and a status question.
    Urgent,
    /// A prompt, a stage's begin, finalize or cancel, a body range.
    Normal,
    /// A piece of a staged prompt's body.
    UploadPiece,
}

impl CommandKind {
    /// The upward rank of a call of this kind (R49).
    pub fn priority(self) -> CommandPriority {
        match self {
            Self::Interrupt | Self::Status => CommandPriority::Urgent,
            Self::Submit
            | Self::StageBegin
            | Self::StageFinalize
            | Self::StageCancel
            | Self::BodyRange
            | Self::SettingsChange
            | Self::AccountSwitch => CommandPriority::Normal,
            Self::StagePiece => CommandPriority::UploadPiece,
        }
    }
}

/// The kinds a `CommandCall` carries: every kind but a piece, which travels
/// as raw bytes in its own `CommandPiece` message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CommandCallKind {
    Submit,
    Interrupt,
    Status,
    StageBegin,
    StageFinalize,
    StageCancel,
    BodyRange,
    SettingsChange,
    AccountSwitch,
}

impl CommandCallKind {
    pub fn min_wire_version(self) -> crate::wire_version::WireVersion {
        crate::wire_version::WireVersion(match self {
            Self::AccountSwitch => 3,
            Self::SettingsChange => 2,
            _ => 1,
        })
    }
}

impl From<CommandCallKind> for CommandKind {
    fn from(kind: CommandCallKind) -> Self {
        match kind {
            CommandCallKind::Submit => Self::Submit,
            CommandCallKind::Interrupt => Self::Interrupt,
            CommandCallKind::Status => Self::Status,
            CommandCallKind::StageBegin => Self::StageBegin,
            CommandCallKind::StageFinalize => Self::StageFinalize,
            CommandCallKind::StageCancel => Self::StageCancel,
            CommandCallKind::BodyRange => Self::BodyRange,
            CommandCallKind::AccountSwitch => Self::AccountSwitch,
            CommandCallKind::SettingsChange => Self::SettingsChange,
        }
    }
}

/// Every call kind, in wire-code order.
pub(crate) const COMMAND_CALL_KINDS: [CommandCallKind; 9] = [
    CommandCallKind::Submit,
    CommandCallKind::Interrupt,
    CommandCallKind::Status,
    CommandCallKind::StageBegin,
    CommandCallKind::StageFinalize,
    CommandCallKind::StageCancel,
    CommandCallKind::BodyRange,
    CommandCallKind::SettingsChange,
    CommandCallKind::AccountSwitch,
];

/// The wire code of each call kind; the decoder reads it back.
pub(crate) fn command_call_kind_code(kind: CommandCallKind) -> u8 {
    match kind {
        CommandCallKind::Submit => 1,
        CommandCallKind::Interrupt => 2,
        CommandCallKind::Status => 3,
        CommandCallKind::StageBegin => 4,
        CommandCallKind::StageFinalize => 5,
        CommandCallKind::StageCancel => 6,
        CommandCallKind::BodyRange => 7,
        CommandCallKind::SettingsChange => 8,
        CommandCallKind::AccountSwitch => 9,
    }
}

/// The call kind a wire code names, if any.
pub(crate) fn command_call_kind_from_code(code: u8) -> Option<CommandCallKind> {
    COMMAND_CALL_KINDS
        .into_iter()
        .find(|kind| command_call_kind_code(*kind) == code)
}

/// A command call's Router arguments as JSON bytes the link never opens:
/// present, and at most the inline bound (A19), so a prompt within 384 KiB
/// goes up in one frame and a larger one is never cut but sent in pieces.
#[derive(Clone, PartialEq, Eq)]
pub struct CommandArguments(Vec<u8>);

impl CommandArguments {
    /// Wraps arguments, refusing empty ones or ones over the inline bound.
    pub fn new(bytes: Vec<u8>) -> Option<Self> {
        (!bytes.is_empty() && bytes.len() <= COMMAND_INLINE_MAX_BYTES).then_some(Self(bytes))
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Always false: empty arguments are never made.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Debug for CommandArguments {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "CommandArguments({} bytes)", self.0.len())
    }
}

/// One piece of a staged prompt's body: present, and at most 16 KiB (R50).
#[derive(Clone, PartialEq, Eq)]
pub struct StagePieceBytes(Vec<u8>);

impl StagePieceBytes {
    /// Wraps a piece, refusing an empty one or one over the piece size.
    pub fn new(bytes: Vec<u8>) -> Option<Self> {
        (!bytes.is_empty() && bytes.len() <= STAGE_PIECE_MAX_BYTES).then_some(Self(bytes))
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Always false: an empty piece is never made.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Debug for StagePieceBytes {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "StagePieceBytes({} bytes)", self.0.len())
    }
}

/// Why the daemon refused a command call before it reached the Router: no
/// effect of the command exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandRefusalReason {
    /// The caller may not drive this session.
    NotAdmitted,
    /// No workspace ticket has been accepted on this connection yet.
    TicketRequired,
    /// The call is malformed for its kind.
    BadRequest,
    /// The daemon's own identity generation is no longer current.
    IdentityNotCurrent,
    /// The daemon has no room reserved for it (A34).
    NoRoom,
}

/// Every refusal reason, in wire-code order.
pub(crate) const COMMAND_REFUSAL_REASONS: [CommandRefusalReason; 5] = [
    CommandRefusalReason::NotAdmitted,
    CommandRefusalReason::TicketRequired,
    CommandRefusalReason::BadRequest,
    CommandRefusalReason::IdentityNotCurrent,
    CommandRefusalReason::NoRoom,
];

/// The wire code of each refusal reason; the decoder reads it back.
pub(crate) fn command_refusal_code(reason: CommandRefusalReason) -> u8 {
    match reason {
        CommandRefusalReason::NotAdmitted => 1,
        CommandRefusalReason::TicketRequired => 2,
        CommandRefusalReason::BadRequest => 3,
        CommandRefusalReason::IdentityNotCurrent => 4,
        CommandRefusalReason::NoRoom => 5,
    }
}

/// The refusal reason a wire code names, if any.
pub(crate) fn command_refusal_from_code(code: u8) -> Option<CommandRefusalReason> {
    COMMAND_REFUSAL_REASONS
        .into_iter()
        .find(|reason| command_refusal_code(*reason) == code)
}

/// How the daemon ends one command call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandWireOutcome {
    /// The Router answered. Its reply, which the link never opens, carries
    /// the full ending: a receipt (a recorded refusal included), "staging",
    /// a piece taken, a status answer or a body range.
    Answered(RouterReply),
    /// The daemon refused the call before the Router: no effect exists.
    Refused(CommandRefusalReason),
    /// The daemon could not reach the Router: the command's fate is unknown.
    Unavailable,
}

#[cfg(test)]
#[path = "command_messages_test.rs"]
mod command_messages_test;
