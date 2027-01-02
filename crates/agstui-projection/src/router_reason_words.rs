//! Human-facing reasons shared by transport notices and the queue.
use crate::SanitizedText;
use agentstudio_gateway_contract::session_commands_ext_wire::SessionCreateRefusalReason;
use switchboard_session_calls::CommandRefusalCode;
use switchboard_session_payloads::{
    WaitingReason,
    session_client::{ActionReason, SettingReason},
};

pub const QUESTION_CHANGED: &str = "This question is no longer open.";
pub const QUESTION_HIDDEN: &str = "You can no longer see this question.";
pub const QUESTION_STALE: &str = "Refresh the chat before responding.";
pub const QUESTION_INVALID: &str = "Check your answer and try again.";
pub const QUESTION_OFFLINE: &str = "Could not save your response.";
pub const QUESTION_PENDING: &str = "A response is already pending.";
pub const QUESTION_UNKNOWN: &str = "Could not confirm your response.";
pub const QUESTION_CHAT: &str = "Return to the chat to respond.";
pub const QUESTION_AMBIGUOUS: &str = "Refresh to identify this question.";

pub fn question_refusal(
    reply: &agentstudio_gateway_contract::local_approval_wire::ApprovalDecideReply,
) -> Option<&'static str> {
    use agentstudio_gateway_contract::local_approval_wire::ApprovalDecideReply as Reply;
    Some(match reply {
        Reply::SavedDecision {} => return None,
        Reply::AlreadyDecided { .. } => "Already answered elsewhere.",
        Reply::TooLate { .. } => QUESTION_CHANGED,
        Reply::Invalid { .. } => QUESTION_INVALID,
        Reply::NotVisible { .. } => QUESTION_HIDDEN,
        Reply::OperationConflict { .. } => "This response conflicts with an earlier one.",
        Reply::Unavailable { .. } => QUESTION_OFFLINE,
    })
}

pub const LOGIN_REQUIRED: &str = "You are signed out on this Mac. Run: codex-router central login";
pub const REQUEST_FAILED: &str = "The request could not be completed. Try again.";
/// Preserve a route's text across the host's declared and unexpected HTTP errors.
pub fn request_reason(message: &str) -> String {
    let text = message.trim();
    if matches!(
        text,
        "login-required" | "backend transport error: login-required"
    ) {
        return LOGIN_REQUIRED.into();
    }
    if text.contains("backend transport error") || text.contains("session unavailable") {
        return REQUEST_FAILED.into();
    }
    let Some(start) = text.find('{') else {
        return if text.is_empty()
            || text.contains("UnexpectedStatus:")
            || text.contains("declared error ")
            || matches!(text.parse::<u16>(), Ok(400..=599))
        {
            REQUEST_FAILED.into()
        } else {
            SanitizedText::sanitize(text).as_str().into()
        };
    };
    let Some(raw) = text.get(start..) else {
        return REQUEST_FAILED.into();
    };
    let Some(Ok(value)) = serde_json::Deserializer::from_str(raw)
        .into_iter::<serde_json::Value>()
        .next()
    else {
        return REQUEST_FAILED.into();
    };
    [
        "/error/message",
        "/error",
        "/message",
        "/data/message",
        "/data/error",
    ]
    .into_iter()
    .filter_map(|key| value.pointer(key)?.as_str())
    .map(str::trim)
    .find(|s| !s.is_empty() && !s.starts_with(['{', '[']))
    .map_or_else(
        || REQUEST_FAILED.into(),
        |s| SanitizedText::sanitize(s).as_str().to_owned(),
    )
}

pub const UNKNOWN_OUTCOME: &str =
    "It may have been sent. Look at the session before you send it again.";
pub const RESTART_GATEWAY: &str = "Restart Switchboard on this Mac to use this.";
pub const ARCHIVED: &str = "This session is archived. You can read it or copy it.";
pub const ARCHIVED_HISTORY_UNAVAILABLE: &str =
    "This chat is archived. Its messages can't be read here yet.";
pub const DISCONNECTED: &str = "Not connected. Your text is still here.";
pub const FILE_TYPE: &str = "Only images and PDF can be sent. Mention a text file with @.";
pub const TOO_MANY_FILES: &str = "A prompt takes up to 32 files.";
pub const START_UNKNOWN: &str = "The session may have been started. Press Enter to ask again.";
pub const CHOICES_REFUSED: &str = "This session's choices aren't available to you.";
pub const CHOICES_READ_FAILED: &str = "The Mac didn't answer. Try again.";
pub const CODEX_DISCONNECTED: &str =
    "Codex chats can't be driven from this TUI yet. Open this chat in Codex.";
pub const CODEX_START_NOTE: &str = "Codex: start it in Codex for now";
pub const CODEX_START: &str = "Codex sessions can't be started from here yet.";

pub fn command(reason: CommandRefusalCode) -> &'static str {
    match reason {
        CommandRefusalCode::RequestIdConflict => {
            "This request was already used for something else. Send it again."
        }
        CommandRefusalCode::RequestRetired => {
            "This request was already answered. Nothing was done twice."
        }
        CommandRefusalCode::RequestExpired => {
            "It took too long to arrive and was not run. Send it again."
        }
        CommandRefusalCode::OutOfOrder => {
            "A newer message of yours arrived first. Send this one again."
        }
        CommandRefusalCode::StateExpired | CommandRefusalCode::SessionStateChanged => {
            "The session changed meanwhile. Look at it, then try again."
        }
        CommandRefusalCode::NoRunningTurn => "No turn is running.",
        CommandRefusalCode::TurnRunning => "A turn is running. Stop it or wait, then try again.",
        CommandRefusalCode::TurnEnded | CommandRefusalCode::TurnAlreadyEnded => {
            "That turn has already ended."
        }
        CommandRefusalCode::SteerUnsupported => {
            "This agent can't take text into a running turn. Queue it instead."
        }
        CommandRefusalCode::QueueFull => {
            "The waiting list is full. Delete or take back a prompt first."
        }
        CommandRefusalCode::VersionMismatch => {
            "This prompt changed meanwhile. The list is up to date now."
        }
        CommandRefusalCode::RecordingBehind => {
            "The Mac is behind with saving. Nothing was sent. Try again in a moment."
        }
        CommandRefusalCode::StopNotSettled => "The stop isn't finished yet. Wait a moment.",
        CommandRefusalCode::PermissionWithdrawn => "You may no longer drive this session.",
        CommandRefusalCode::ForkUnsupported => "This agent can't copy a session.",
        CommandRefusalCode::ForkUnavailable => "The Mac couldn't make the copy. Try again.",
        CommandRefusalCode::ForkRefused => "The copy was refused. Nothing was made.",
        CommandRefusalCode::CompactUnsupported => "This agent can't compact.",
        CommandRefusalCode::SessionClosed => "This session is closed. Reopen it to go on.",
        CommandRefusalCode::SessionArchived => ARCHIVED,
        CommandRefusalCode::SessionEnded => "This session has ended. You can still read it.",
        CommandRefusalCode::RewindUnsupported => "Undo isn't available for this agent yet.",
        CommandRefusalCode::EmptyTitle => "A title can't be empty.",
        CommandRefusalCode::AgentRenameUnsupported => {
            "Only the title here changes, not the agent's own."
        }
        CommandRefusalCode::ContentUnsupported => "This agent can't take what is in this prompt.",
        CommandRefusalCode::PromptTooLarge => "This prompt is too large.",
        CommandRefusalCode::StageRetired => {
            "The upload was cut off. Your text is still here. Send it again."
        }
        CommandRefusalCode::StageMismatch => {
            "The upload arrived damaged and was not used. Send it again."
        }
        CommandRefusalCode::HistoryNotRestored => {
            "The agent couldn't bring this session back. Start a new one or copy it."
        }
        CommandRefusalCode::BodyHashMismatch => {
            "The saved text is damaged. What is left is in the list."
        }
        CommandRefusalCode::UnknownEntry => "That prompt is no longer in the list.",
    }
}
pub fn waiting(reason: WaitingReason) -> &'static str {
    match reason {
        WaitingReason::AccountSwitching => "waiting for the account switch to finish",
        WaitingReason::TurnRunning => "after this turn",
        WaitingReason::StopSettling => "the stop isn't finished yet",
        WaitingReason::RecordingBehind => "the Mac is behind with saving",
        WaitingReason::CentralUnavailable => "Switchboard can't be reached; goes on by itself",
        WaitingReason::TextUnreadable => "its text can't be read just now; tries again",
        WaitingReason::Stopped => "held: you stopped the turn",
        WaitingReason::SessionClosed => "held: the session was closed",
        WaitingReason::Restarted => "held: the Router was restarted",
        WaitingReason::AgentGone => "held: the agent isn't there",
        WaitingReason::ConfirmNeeded => "held: your rights changed; send it again to confirm",
        WaitingReason::BehindHeld => "held behind another prompt",
        WaitingReason::ContentUnsupported => "can't be sent: the agent doesn't take it",
        WaitingReason::TextDamaged => "can't be sent: its text is damaged",
        WaitingReason::SenderMayNotDrive => "can't be sent: its sender may no longer drive",
        WaitingReason::MayHaveBeenSent => "may have been sent; won't be sent again",
    }
}
fn bounded(value: &str, limit: usize) -> String {
    let safe = SanitizedText::sanitize(value);
    let single = safe
        .as_str()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if single.chars().count() <= limit {
        single
    } else {
        format!(
            "{}…",
            single
                .chars()
                .take(limit.saturating_sub(1))
                .collect::<String>()
        )
    }
}
pub fn unknown(code: &str) -> String {
    format!(
        "The Router refused this for a reason this version doesn't know ({}).",
        bounded(code, 23)
    )
}
pub fn refusal(code: &str) -> String {
    if code == "sideChatUnsupported" {
        return "This agent can't take a side question.".into();
    }
    serde_json::from_value::<CommandRefusalCode>(code.into())
        .map_or_else(|_| unknown(code), |r| command(r).to_owned())
}
pub fn queue_reason(code: &str) -> String {
    serde_json::from_value::<WaitingReason>(code.into())
        .map_or_else(|_| unknown(code), |r| waiting(r).to_owned())
}
pub fn relay_lost(ms: u64) -> String {
    format!(
        "Connection lost at {:02}:{:02}. What you see is from then. Close this window and open it again.",
        ms / 3600000 % 24,
        ms / 60000 % 60
    )
}
pub fn lost(ms: u64) -> String {
    format!(
        "Connection lost at {:02}:{:02}. What you see is from then. Trying again …",
        ms / 3600000 % 24,
        ms / 60000 % 60
    )
}
pub fn file_name(name: &str) -> String {
    bounded(name, 24)
}

pub fn file_size_notice(name: &str, size: &str, agent: &str, maximum: &str) -> String {
    let detail = format!(" is {size}. {agent} takes up to {maximum}.");
    let room = 88_usize.saturating_sub(detail.chars().count());
    if room < 2 {
        return bounded(&detail, 90);
    }
    format!(r#""{}"{detail}"#, bounded(name, room.min(24)))
}

pub fn file_notice(name: &str, message: &str) -> String {
    // Keep the reason intact. A long reason can use the line on its own.
    let room = 90_usize.saturating_sub(message.chars().count() + 3);
    if room < 2 {
        return bounded(message, 90);
    }
    format!("{} · {message}", bounded(name, room.min(24)))
}

pub fn unsupported_attachment(agent: &str, media: &str) -> String {
    let kind = match media {
        "application/pdf" => {
            let name = bounded(agent, 62);
            return format!(
                "{name} can't take PDFs as attachments. Write the file's path in the prompt, and {name} reads it."
            );
        }
        "image/png" => "PNG",
        "image/jpeg" => "JPEG",
        "image/gif" => "GIF",
        "image/webp" => "WebP",
        _ => return FILE_TYPE.into(),
    };
    format!("{} can't take {kind} files.", bounded(agent, 62))
}

pub fn refused_file(name: &str) -> String {
    file_notice(name, command(CommandRefusalCode::ContentUnsupported))
}
pub fn older(mac: &str) -> String {
    if mac == "another Mac" || mac.trim().is_empty() {
        return "The Router there is older. Update it to use this.".into();
    }
    let mac = if mac == "this-mac" { "this Mac" } else { mac };
    format!(
        "The Router on {} is older. Update it to use this.",
        bounded(mac, 42)
    )
}
pub fn setting(reason: SettingReason, value: &str) -> String {
    match reason {
        SettingReason::NotOpen => command(CommandRefusalCode::SessionClosed).into(),
        SettingReason::NeedsApproval => "Bypass needs an approval in Switchboard.".into(),
        SettingReason::NotOffered => {
            "This agent no longer offers that. The list is up to date now.".into()
        }
        SettingReason::AgentRefused if value.trim().is_empty() => {
            "The agent refused the change.".into()
        }
        SettingReason::AgentRefused => format!(
            "The agent refused the change. It keeps \"{}\".",
            bounded(value, 45)
        ),
        SettingReason::NotKnown => "The change may have been made. Open the list to see.".into(),
        SettingReason::TurnRunning => command(CommandRefusalCode::TurnRunning).into(),
    }
}
pub fn action(reason: ActionReason, agent: &str) -> String {
    match reason {
        ActionReason::RouterNotConnected => CODEX_DISCONNECTED.into(),
        ActionReason::NotOwner => "Only the owner of this Mac can do that here.".into(),
        ActionReason::NotDriver => "You may read this session, not drive it.".into(),
        ActionReason::AgentCannot => format!("{} can't do that.", bounded(agent, 72)),
        ActionReason::NotOpen => command(CommandRefusalCode::SessionClosed).into(),
        ActionReason::NotLoaded => "The agent isn't loaded yet. Send a prompt first.".into(),
        ActionReason::NoCatalogue => {
            format!(
                "{} didn't report any model or mode choices.",
                bounded(agent, 48)
            )
        }
    }
}
pub fn start(reason: SessionCreateRefusalReason, mac: &str) -> String {
    use SessionCreateRefusalReason as R;
    let mac = match mac.trim() {
        "this-mac" => "this Mac",
        "" => "another Mac",
        other => other,
    };
    let subject = match mac {
        "this Mac" => "This Mac",
        "another Mac" => "Another Mac",
        other => other,
    };
    match reason {
        R::CreatorNotAllowed => "Only an owner of the organization can start sessions.".into(),
        R::MachineOffline => format!(
            "{} is offline. Your text is still here.",
            bounded(subject, 50)
        ),
        R::FullAccessForbidden => setting(SettingReason::NeedsApproval, ""),
        R::AuthenticationRequired => "Sign in to Switchboard again to start a session.".into(),
        R::WorkspaceRequired
        | R::WorkspaceNotFound
        | R::WorkspaceNotActive
        | R::WorkspaceNotAllowed => "This workspace can't be used here. Choose another one.".into(),
        R::MachineOwnerNotMember => {
            format!("The owner of {} isn't in this workspace.", bounded(mac, 48))
        }
        R::MachineDoesNotHandleCreate => older(mac),
        R::UnsupportedProgram => format!("{} can't start this agent.", bounded(subject, 58)),
        R::ExecutionFailed => "The agent didn't start. Your text is still here.".into(),
        R::CapabilityUnavailable => {
            format!("{} can't start sessions right now.", bounded(subject, 53))
        }
        R::OperationConflict => {
            "This start was already used. Press Enter to start a new one.".into()
        }
        R::CallerMismatch
        | R::ParentNotActive
        | R::ParentIsDelegate
        | R::CrossWorkspaceDelegateDenied
        | R::InvalidArguments => "Switchboard refused the start. Nothing was started.".into(),
    }
}
pub fn files(reason: switchboard_session_payloads::session_client::FileRefusal) -> &'static str {
    match reason {
        switchboard_session_payloads::session_client::FileRefusal::FolderMissing => {
            "The session's folder is gone."
        }
    }
}
pub const BEING_DELIVERED: &str = "This prompt is being sent right now.";
pub const ALREADY_PLACED: &str = "This prompt was already sent.";
pub const PAGE_SESSION_CHANGED: &str = "The chat changed. Open it again to read these messages.";
pub const PAGE_REVOKED: &str = "You can no longer read this chat.";
pub const PAGE_UNAVAILABLE: &str = "Couldn't load these messages. Try again.";
pub const PAGE_RESYNC_EXHAUSTED: &str =
    "The chat changed while loading earlier messages. Scroll up to try again.";
pub const PAGE_INVALID: &str = "Couldn't read this page of messages. Reload the chat.";
pub const NEWEST_TOO_LARGE: &str = "The newest message is too large to show here.";
pub const MESSAGE_TOO_LARGE: &str = "This message is too large to show here.";
pub fn command_refused(
    cause: agentstudio_gateway_contract::session_command_wire::CommandRefusalCause,
) -> &'static str {
    use agentstudio_gateway_contract::session_command_wire::CommandRefusalCause as Cause;
    match cause {
        Cause::NotAdmitted => "This Mac didn't admit the session.",
        Cause::BadRequest => "The Mac couldn't read the request.",
        Cause::TicketRequired => "This session needs a ticket.",
        Cause::NoRoom => "The queue is full.",
        Cause::IdentityNotCurrent => "This session's identity is no longer current.",
    }
}

pub fn not_taken(
    reason: agentstudio_gateway_contract::session_command_wire::CommandNotTakenReason,
    mac: &str,
) -> String {
    use agentstudio_gateway_contract::session_command_wire::CommandNotTakenReason as R;
    match reason {
        R::OlderRouter => older(mac),
        R::BadRequest => command(CommandRefusalCode::ContentUnsupported).into(),
        R::ConflictingContent => command(CommandRefusalCode::RequestIdConflict).into(),
        R::AlreadySettled => command(CommandRefusalCode::RequestRetired).into(),
        R::TooManyCommands | R::TooManyStages | R::NoRoom => {
            "The gateway is busy. Nothing was sent. Try again in a moment.".into()
        }
        R::EmptyPrompt => "Type a prompt first.".into(),
        R::InlineSized => "This prompt fits in one message. Send it again.".into(),
    }
}

#[cfg(test)]
#[path = "router_reason_words_test.rs"]
mod tests;

use agentstudio_gateway_contract::session_commands_ext_wire::{
    AccountSwitchPhase as Phase, AccountSwitchRefusalCode as Code, AccountSwitchWarning as Warning,
};
pub fn account_phase(phase: Phase) -> &'static str {
    match phase {
        Phase::PendingAtTurnEnd => "Waiting for this turn to finish",
        Phase::RebindingAffinity => "Updating account selection",
        Phase::QuiescingSource => "Closing the original chat",
        Phase::PreflightCollisionCheck => "Checking the destination",
        Phase::BackingUp => "Backing up chat",
        Phase::Moving => "Moving chat",
        Phase::PinUpdating => "Saving account selection",
        Phase::OpeningTarget => "Opening the new account",
        Phase::QuiescingTargetForRollback => "Closing the new account",
        Phase::RollingBack => "Restoring the original account",
        Phase::RollbackPending => "Rollback pending",
    }
}
pub fn account_warning(warning: &Warning) -> &'static str {
    match warning {
        Warning::BelowWeeklyFloor { .. } => "Remaining quota is at or below the weekly floor.",
        Warning::QuotaExhausted { .. } => "This account has used its quota.",
        Warning::AccountInCooldown { .. } => "This account is cooling down.",
        Warning::QuotaReadingStale => "Quota information is missing or out of date.",
    }
}
pub fn account_refusal(code: Code) -> &'static str {
    match code {
        Code::AlreadyOnProfile => "This account is already active.",
        Code::ProfileNotEligible => "This account cannot be selected.",
        Code::ProfileNotFound => "That account is no longer available.",
        Code::SwitchAlreadyInProgress => "An account switch is already in progress.",
        Code::RequestIdConflict => "The retry details do not match the original request.",
        Code::TurnStalledUseCancelAndContinue => {
            "This turn is out of quota. Cancel it and continue on another account."
        }
        Code::SupersededByNewSwitch => "A newer switch replaced this one.",
        Code::InterruptedByRestart => "The Router restarted during the switch.",
        Code::TargetCollision => "A copy of this chat already exists on the other account.",
        Code::UnknownChatArtifact => "This chat contains files the Router cannot move.",
        Code::UnsupportedMediaCasFiles => "This chat contains media that cannot be moved.",
        Code::UnsafeProfilePath => "The account location cannot be used safely.",
        Code::BackupFailed => "Could not back up this chat.",
        Code::DatabaseCorrupt => "The chat database is damaged.",
        Code::AffinityRebindFailed => "Could not update the session account.",
        Code::PinConflict => "The session account changed elsewhere.",
        Code::RollbackPending => "Prompts are paused until the original account is restored.",
        Code::SingleAccountHarnessUntilProxyV2 => "This session uses a single account.",
        Code::TargetRequiredUntilProxyV2 => "Choose a destination account.",
        Code::UnsupportedHarness => "This agent does not support switching accounts.",
        Code::PermissionDenied => "You do not have permission to switch accounts.",
    }
}
