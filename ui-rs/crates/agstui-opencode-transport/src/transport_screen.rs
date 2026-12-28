use super::{Arc, Attachment, DrivingCore, HashMap, SessionExecution, SessionRef};
use std::collections::{HashSet, VecDeque};

pub(crate) struct ReturnedPrompt {
    pub target: SessionRef,
    pub text: String,
    pub reason: String,
}
#[derive(Default)]
pub(crate) struct PromptRecovery {
    pub drafts: VecDeque<ReturnedPrompt>,
    pub returned: HashSet<String>,
    pub polling: HashSet<String>,
}

#[derive(Default)]
pub(crate) struct Screen {
    pub relay_lost: Option<u64>,
    pub selection: crate::client_selection::ClientSelection,
    pub core: DrivingCore,
    pub attachment: Option<Attachment>,
    pub generation: u64,
    pub focus_revision: Arc<()>,
    pub focused: Option<SessionRef>,
    pub executions: HashMap<String, SessionExecution>,
    pub names: crate::session_names::SessionNames,
    pub recovery: PromptRecovery,
    pub forks: HashMap<SessionRef, crate::fork_origin::ForkOrigin>,
    pub refresh_metadata: Option<SessionRef>,
    pub reopen_requests: HashMap<SessionRef, String>,
    pub closed: std::collections::HashSet<SessionRef>,
    pub archived: std::collections::HashSet<SessionRef>,
    pub(crate) focus_sequence: u64,
    pub(crate) pending_focus: Option<(String, u64)>,
}
