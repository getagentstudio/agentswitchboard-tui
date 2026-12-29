//! The command machine's vocabulary (M4, gw/DEL-05): what a person's action
//! is, the states a command passes through (R43, session-stream R62), the
//! calls it sends up the link, the answers that come back and the effects
//! the gateway acts on. Kept apart from the machine so each state, step and
//! answer is one named variant with its own payload.

use std::time::Duration;

use agentstudio_link_wire::{
    CommandKind, CommandPriority, CommandRefusalReason, EventNumber, RequestId, SessionRef,
};
use uuid::Uuid;

use crate::link_instant::LinkInstant;

/// The lasting request id of one person's action: made once and saved with
/// the screen's own id before anything is sent (R42). A status question
/// names it; the link's per-call `RequestId` never outlives a connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CommandId(pub Uuid);

/// The caller's digest of an action's content: the same command id with
/// different content is refused (R42).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ContentFingerprint(pub u64);

/// What a person asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandAction {
    /// A prompt of `body_bytes` encoded bytes: inline up to the inline bound
    /// (A19), otherwise begin, pieces and finalize (R50, D18).
    Prompt { body_bytes: usize },
    /// Inline session action awaiting a provider response, without a composer draft.
    LongSessionAction,
    /// A stop for the running turn; it cancels the session's stages not yet
    /// admitted (R49).
    Interrupt,
    /// A read of part of a large message body.
    BodyRange,
}

/// Why the machine has no answer for a command it sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnknownCause {
    /// The link dropped with the command's call in flight: the next
    /// connection asks what happened (R42).
    LinkDropped,
    /// Its call passed the call bound (A17, R44) unanswered.
    CallBoundPassed,
    /// The daemon could not reach the Router.
    RouterUnavailable,
    /// A staged prompt stopped before it was admitted (a step refused or
    /// unanswered, or the stage expired, A36): the status question retires
    /// the stage and settles it.
    StageAbandoned,
}

/// Where one command is. A command never leaves `Unknown`, `CannotTellYet`
/// or `Unreachable` by sending itself again; only an answer moves it (R42).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandState {
    /// Saved and waiting its turn; nothing of it has left this machine.
    PendingSend,
    /// Its one inline call is on the link, unanswered, due by the deadline.
    InFlight {
        call: RequestId,
        call_deadline: LinkInstant,
    },
    /// A staged prompt between begin and its finalize's answer; the stage
    /// machine holds which step.
    Staging,
    /// Its fate is unknown (R43 "may have happened"): never replayed.
    Unknown { cause: UnknownCause },
    /// A status question is on the link, due by the deadline.
    CheckingStatus {
        call: RequestId,
        call_deadline: LinkInstant,
    },
    /// The Router could not tell yet; ask again (R43).
    CannotTellYet,
    /// No answer to the status question: shown as unknown (R43).
    Unreachable,
}

/// The state of a request the Router holds a receipt for, exactly as
/// session-stream R62 lists it; the gateway keeps no shorter list (R43).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RouterCommandState {
    Received,
    Queued,
    Paused,
    /// The Router holds an exclusive saved claim; the agent may not have it.
    Claimed,
    /// Placed in the history; never reported as "ran".
    Placed,
    /// The agent's first output carrying the request is saved.
    SeenAtAgent,
    Ended,
    /// It failed before any effect.
    FailedBeforeEffect,
    /// An unresolved claim: no proof either way, never "done" or "not sent".
    MayHaveHappened,
    /// The Router refused it and recorded the refusal: a receipt, never "not
    /// admitted", with the Router's reason.
    Refused {
        reason: String,
    },
    /// Deleted from the waiting list before it was delivered: the person
    /// removed it, so its text is not handed back.
    Cancelled,
    /// Pulled back to the composer from the waiting list before it was
    /// delivered.
    PulledBack,
    /// Its waiting entry expired before it was delivered.
    Expired,
}

impl RouterCommandState {
    /// True when the receipt proves the request had no effect: a recorded
    /// refusal, a failure before any effect, or a waiting entry deleted,
    /// pulled back or expired before delivery.
    pub fn proves_no_effect(&self) -> bool {
        matches!(
            self,
            Self::Refused { .. }
                | Self::FailedBeforeEffect
                | Self::Cancelled
                | Self::PulledBack
                | Self::Expired
        )
    }

    /// True when a prompt's text goes back to the composer for this receipt
    /// (R44): every no-effect state but a deletion, whose text the person
    /// threw away.
    pub fn gives_text_back(&self) -> bool {
        match self {
            Self::Refused { .. } | Self::FailedBeforeEffect | Self::PulledBack | Self::Expired => {
                true
            }
            Self::Received
            | Self::Queued
            | Self::Paused
            | Self::Claimed
            | Self::Placed
            | Self::SeenAtAgent
            | Self::Ended
            | Self::MayHaveHappened
            | Self::Cancelled => false,
        }
    }
}

/// How a command ends. Each is final.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandSettlement {
    /// The Router saved it: the receipt's event number and the state it
    /// holds the request in, a recorded refusal included (R43, R62).
    OnRecord {
        receipt: EventNumber,
        state: RouterCommandState,
    },
    /// The Router read its log to the end, found no receipt and retired the
    /// request: never admitted afterwards (R43).
    NotAdmitted,
    /// Refused before the Router: no effect exists.
    Refused(CommandRefusalReason),
    /// A staged prompt cancelled before it was admitted (R49).
    Cancelled,
}

/// One step a command sends up the link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallStep {
    Submit,
    Interrupt,
    BodyRange,
    Status,
    StageBegin {
        body_bytes: usize,
    },
    /// The body bytes `offset..offset + len` of the caller's spool.
    StagePiece {
        stage_id: String,
        stage_seq: u32,
        offset: usize,
        len: usize,
    },
    StageFinalize {
        stage_id: String,
    },
    StageCancel {
        stage_id: String,
    },
}

impl CallStep {
    /// The wire kind this step travels as.
    pub fn kind(&self) -> CommandKind {
        match self {
            Self::Submit => CommandKind::Submit,
            Self::Interrupt => CommandKind::Interrupt,
            Self::BodyRange => CommandKind::BodyRange,
            Self::Status => CommandKind::Status,
            Self::StageBegin { .. } => CommandKind::StageBegin,
            Self::StagePiece { .. } => CommandKind::StagePiece,
            Self::StageFinalize { .. } => CommandKind::StageFinalize,
            Self::StageCancel { .. } => CommandKind::StageCancel,
        }
    }

    /// Its upward rank (R49).
    pub fn priority(&self) -> CommandPriority {
        self.kind().priority()
    }

    /// True for the steps of a staged prompt.
    pub fn is_stage_step(&self) -> bool {
        matches!(
            self,
            Self::StageBegin { .. }
                | Self::StagePiece { .. }
                | Self::StageFinalize { .. }
                | Self::StageCancel { .. }
        )
    }
}

/// One call the gateway writes up the link now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutboundCall {
    pub call: RequestId,
    pub command_id: CommandId,
    pub session: SessionRef,
    pub step: CallStep,
}

/// One call's answer, read from the daemon's reply and the Router's JSON
/// by the caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallAnswer {
    /// The daemon identified an unsupported request before forwarding it.
    OlderRouter,
    /// The Router holds a receipt (inline, finalize, or a status answer):
    /// its event number and the request's state (R43, R62).
    OnRecord {
        receipt: EventNumber,
        state: RouterCommandState,
    },
    /// Begin answered "staging", never "accepted" (R44): the stage's id and
    /// the expiry the Router set (A36).
    Staging {
        stage_id: String,
        expires_in: Duration,
    },
    /// One piece taken.
    PieceTaken,
    /// The stage was cancelled; it is never admitted.
    StageCancelled,
    /// Status: the request was retired, never admitted.
    NotAdmitted,
    /// Status: the Router cannot tell yet.
    CannotTellYet,
    /// The daemon refused the call before the Router.
    Refused(CommandRefusalReason),
    /// The daemon could not reach the Router.
    Unavailable,
}

/// What the gateway does because of an event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandEffect {
    /// The prompt's text goes back to the composer: refused, not admitted,
    /// cancelled, or its fate still unknown at the call bound (R44).
    ReturnTextToComposer { command_id: CommandId },
    /// An interrupt was issued: the session's stages not yet admitted are
    /// cancelled (R49).
    CancelOpenStages { session: SessionRef },
    /// The command ended.
    Settled {
        command_id: CommandId,
        settlement: CommandSettlement,
    },
}

/// Why an action is not taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SubmitRefusal {
    #[error("the same request id with different content")]
    ConflictingContent,
    #[error("the request id already ended")]
    AlreadySettled,
    #[error("too many commands not yet ended")]
    TooManyCommands,
    #[error("an empty prompt")]
    EmptyPrompt,
    #[error("too many open stages for this session")]
    TooManyStages,
    #[error("no room reserved for this stage")]
    NoRoom,
    #[error("a request within the inline bound goes inline, not in pieces")]
    InlineSized,
}

/// Why a status question is not asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum StatusAskRefusal {
    #[error("no such command")]
    UnknownCommand,
    /// The command already has `MAX_STATUS_CALLS_PER_COMMAND` questions on
    /// the link, each still able to settle it; none is dropped to make room.
    #[error("the command already has the most status questions on the link")]
    TooManyStatusQuestions,
    #[error("the command's fate is not unknown, or it already ended")]
    NotUnknown,
    #[error("too many commands are held to ask about one more")]
    TooManyCommands,
}

/// Why an answer changed nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AnswerRefusal {
    #[error("no call in flight has this number")]
    UnknownCall,
    #[error("the answer does not fit the call's step")]
    UnexpectedAnswer,
}
