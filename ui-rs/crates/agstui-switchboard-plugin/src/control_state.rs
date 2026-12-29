use super::{ActiveSession, QueuePauseReason, WaitingPromptSummary};
pub(crate) const WAITING: &str = "switchboard.waiting_prompts";
pub(crate) const SEND: &str = "switchboard.queue_send_now";
pub(crate) const DELETE: &str = "switchboard.queue_delete";
pub(crate) const PULL: &str = "switchboard.queue_pull_back";
pub(crate) const RESUME: &str = "switchboard.queue_resume";
pub(crate) const RENAME: &str = "switchboard.rename";
pub(crate) const FORK: &str = "switchboard.btw";
pub(crate) const REWIND: &str = "switchboard.rewind";
pub(crate) const REOPEN: &str = "switchboard.reopen";
pub(crate) const CLOSE: &str = "switchboard.close";
pub(crate) const ARCHIVE: &str = "switchboard.archive";
pub(crate) const COMMANDS: [(&str, &str); 11] = [
    (WAITING, "Waiting prompts"),
    (REOPEN, "Open chat again"),
    (REWIND, "Undo Switchboard message"),
    (SEND, "Send now"),
    (DELETE, "Delete queued prompt"),
    (PULL, "Take back"),
    (RESUME, "Resume queue"),
    (RENAME, "Rename Switchboard session"),
    (FORK, "Ask a question in a new chat (/btw)"),
    (CLOSE, "Close chat"),
    (ARCHIVE, "Archive chat"),
];

pub(crate) fn sendable(entry: &WaitingPromptSummary) -> bool {
    use agentstudio_gateway_contract::observation_records::WaitingPromptState as S;
    matches!(entry.state, S::Queued | S::Paused)
}
pub(crate) fn registered(name: &str) -> bool {
    use agstui_driving_core::client_capability::{Answer, Capability};
    name != FORK || matches!(Capability::SideChat.declaration(), Answer::Served(_))
}
pub(crate) fn enabled(active: &ActiveSession, name: &str) -> bool {
    match name {
        REOPEN => active.closed && !active.archived,
        CLOSE => !active.closed && !active.archived,
        RENAME | FORK | REWIND | ARCHIVE => registered(name) && !active.archived,
        WAITING => active.has_waiting_prompts(),
        SEND => active.waiting_prompts.iter().any(sendable),
        RESUME => {
            !active.waiting_prompts.is_empty()
                && matches!(
                    active.queue_paused,
                    Some(
                        QueuePauseReason::Restart
                            | QueuePauseReason::UserInterrupt
                            | QueuePauseReason::Unspecified
                    )
                )
        }
        _ => !active.waiting_prompts.is_empty(),
    }
}

pub(crate) fn command_states(active: Option<&ActiveSession>) -> [bool; COMMANDS.len()] {
    COMMANDS.map(|(name, _)| active.is_some_and(|session| enabled(session, name)))
}

#[derive(Default)]
pub(crate) struct PublishedControls(pub(crate) [bool; COMMANDS.len()]);
impl PublishedControls {
    pub(crate) fn matches(&self, active: &ActiveSession) -> bool {
        self.0 == command_states(Some(active))
    }
}
