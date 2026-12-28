use super::{Arc, Attachment, DrivingCore, HashMap, SessionExecution, SessionRef};
use std::collections::{HashSet, VecDeque};

use agentstudio_gateway_contract::session_command_wire::SessionCommandStatusArguments as Status;
use agentstudio_link_core::LinkInstant;
use agstui_driving_core::TabMark;
use tokio::sync::Notify;
#[derive(Default)]
pub(crate) struct TabActivity {
    pub front: Option<String>,
    pub local: Vec<SessionRef>,
    pub marks: HashMap<SessionRef, TabMark>,
    pub left_running: std::collections::HashSet<SessionRef>,
    pub next: usize,
    pub revision: Arc<()>,
    pub unsupported: bool,
    pub wake: Arc<Notify>,
    pub disconnected: bool,
}
pub(crate) struct StatusCheck {
    pub args: Status,
    pub created: LinkInstant,
    pub next: Option<LinkInstant>,
    pub attempt: usize,
}

pub(crate) struct ReturnedPrompt {
    pub target: SessionRef,
    pub text: String,
    pub reason: Option<String>,
}
#[derive(Default)]
pub(crate) struct PromptRecovery {
    pub drafts: VecDeque<ReturnedPrompt>,
    pub returned: HashSet<String>,
    pub recent: VecDeque<StatusCheck>,
    pub worker: bool,
    pub changed: Arc<tokio::sync::Notify>,
    pub status_read: Arc<tokio::sync::Mutex<()>>,
}

#[derive(Default)]
pub(crate) struct Screen {
    pub directory_dirty: bool,
    pub store_lagged: bool,
    pub connection: agstui_driving_core::ChatConnection,
    pub live_revision: u64,
    pub selection: crate::client_selection::ClientSelection,
    pub core: DrivingCore,
    pub attachment: Option<Attachment>,
    pub generation: u64,
    pub focus_revision: Arc<()>,
    pub focused: Option<SessionRef>,
    pub executions: HashMap<String, SessionExecution>,
    pub names: crate::session_names::SessionNames,
    pub tabs: TabActivity,
    pub recovery: PromptRecovery,
    pub forks: HashMap<SessionRef, crate::fork_origin::ForkOrigin>,
    pub refresh_metadata: Option<SessionRef>,
    pub reopen_requests: HashMap<SessionRef, String>,
    pub closed: std::collections::HashSet<SessionRef>,
    pub archived: std::collections::HashSet<SessionRef>,
    pub(crate) focus_sequence: u64,
    pub(crate) pending_focus: Option<(String, u64)>,
}
