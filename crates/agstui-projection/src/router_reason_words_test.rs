use super::*;

#[test]
fn login_required_gives_the_local_sign_in_command() {
    for reason in ["login-required", "backend transport error: login-required"] {
        assert_eq!(
            request_reason(reason),
            "You are signed out on this Mac. Run: codex-router central login"
        );
    }
}

#[test]
fn reasons_use_the_approved_sentence_at_the_wire_boundary() {
    for (code, expected) in [
        (
            "requestIdConflict",
            "This request was already used for something else. Send it again.",
        ),
        (
            "requestRetired",
            "This request was already answered. Nothing was done twice.",
        ),
        (
            "requestExpired",
            "It took too long to arrive and was not run. Send it again.",
        ),
        (
            "outOfOrder",
            "A newer message of yours arrived first. Send this one again.",
        ),
        (
            "stateExpired",
            "The session changed meanwhile. Look at it, then try again.",
        ),
        (
            "sessionStateChanged",
            "The session changed meanwhile. Look at it, then try again.",
        ),
        ("noRunningTurn", "No turn is running."),
        (
            "turnRunning",
            "A turn is running. Stop it or wait, then try again.",
        ),
        ("turnEnded", "That turn has already ended."),
        ("turnAlreadyEnded", "That turn has already ended."),
        (
            "steerUnsupported",
            "This agent can't take text into a running turn. Queue it instead.",
        ),
        (
            "queueFull",
            "The waiting list is full. Delete or take back a prompt first.",
        ),
        (
            "versionMismatch",
            "This prompt changed meanwhile. The list is up to date now.",
        ),
        (
            "recordingBehind",
            "The Mac is behind with saving. Nothing was sent. Try again in a moment.",
        ),
        (
            "stopNotSettled",
            "The stop isn't finished yet. Wait a moment.",
        ),
        (
            "permissionWithdrawn",
            "You may no longer drive this session.",
        ),
        ("forkUnsupported", "This agent can't copy a session."),
        (
            "forkUnavailable",
            "The Mac couldn't make the copy. Try again.",
        ),
        ("forkRefused", "The copy was refused. Nothing was made."),
        ("compactUnsupported", "This agent can't compact."),
        (
            "sessionClosed",
            "This session is closed. Reopen it to go on.",
        ),
        (
            "sessionArchived",
            "This session is archived. You can read it or copy it.",
        ),
        (
            "sessionEnded",
            "This session has ended. You can still read it.",
        ),
        (
            "rewindUnsupported",
            "Undo isn't available for this agent yet.",
        ),
        ("emptyTitle", "A title can't be empty."),
        (
            "agentRenameUnsupported",
            "Only the title here changes, not the agent's own.",
        ),
        (
            "contentUnsupported",
            "This agent can't take what is in this prompt.",
        ),
        ("promptTooLarge", "This prompt is too large."),
        (
            "stageRetired",
            "The upload was cut off. Your text is still here. Send it again.",
        ),
        (
            "stageMismatch",
            "The upload arrived damaged and was not used. Send it again.",
        ),
        (
            "historyNotRestored",
            "The agent couldn't bring this session back. Start a new one or copy it.",
        ),
        (
            "bodyHashMismatch",
            "The saved text is damaged. What is left is in the list.",
        ),
        ("unknownEntry", "That prompt is no longer in the list."),
    ] {
        assert_eq!(refusal(code), expected);
        assert!(expected.chars().count() <= 90);
    }
    for (code, expected) in [
        ("turnRunning", "after this turn"),
        ("stopSettling", "the stop isn't finished yet"),
        ("recordingBehind", "the Mac is behind with saving"),
        (
            "centralUnavailable",
            "Switchboard can't be reached; goes on by itself",
        ),
        (
            "textUnreadable",
            "its text can't be read just now; tries again",
        ),
        ("stopped", "held: you stopped the turn"),
        ("sessionClosed", "held: the session was closed"),
        ("restarted", "held: the Router was restarted"),
        ("agentGone", "held: the agent isn't there"),
        (
            "confirmNeeded",
            "held: your rights changed; send it again to confirm",
        ),
        ("behindHeld", "held behind another prompt"),
        (
            "contentUnsupported",
            "can't be sent: the agent doesn't take it",
        ),
        ("textDamaged", "can't be sent: its text is damaged"),
        (
            "senderMayNotDrive",
            "can't be sent: its sender may no longer drive",
        ),
        ("mayHaveBeenSent", "may have been sent; won't be sent again"),
    ] {
        assert_eq!(queue_reason(code), expected);
    }
    assert_eq!(
        refusal("future"),
        "The Router refused this for a reason this version doesn't know (future)."
    );
    assert!(refusal(&"x".repeat(128)).chars().count() <= 90);
}

#[test]
fn notices_use_locality_and_omit_absent_kept_values() {
    assert_eq!(
        older("another Mac"),
        "The Router there is older. Update it to use this."
    );
    assert_eq!(
        older("this-mac"),
        "The Router on this Mac is older. Update it to use this."
    );
    assert_eq!(
        setting(SettingReason::AgentRefused, ""),
        "The agent refused the change."
    );
    assert_eq!(
        setting(SettingReason::NotOpen, ""),
        "This session is closed. Reopen it to go on."
    );
    assert_eq!(
        action(ActionReason::NotOpen, ""),
        "This session is closed. Reopen it to go on."
    );
}

#[test]
fn start_sentences_normalize_generic_mac_names() {
    use SessionCreateRefusalReason::{CapabilityUnavailable, MachineOffline, UnsupportedProgram};
    for (name, start_name) in [
        ("this Mac", "This Mac"),
        ("this-mac", "This Mac"),
        ("another Mac", "Another Mac"),
        ("  ", "Another Mac"),
        ("eMac", "eMac"),
    ] {
        assert_eq!(
            start(MachineOffline, name),
            format!("{start_name} is offline. Your text is still here.")
        );
        assert_eq!(
            start(UnsupportedProgram, name),
            format!("{start_name} can't start this agent.")
        );
        assert_eq!(
            start(CapabilityUnavailable, name),
            format!("{start_name} can't start sessions right now.")
        );
    }
}

#[test]
fn pdf_refusal_explains_the_path_for_the_named_agent() {
    for agent in ["Claude", "Cursor"] {
        assert_eq!(
            unsupported_attachment(agent, "application/pdf"),
            format!(
                "{agent} can't take PDFs as attachments. Write the file's path in the prompt, and {agent} reads it."
            )
        );
    }
    assert_eq!(
        unsupported_attachment("Claude", "image/webp"),
        "Claude can't take WebP files."
    );
}
