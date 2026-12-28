use super::{Arc, Attachment, DrivingCore, HashMap, SessionRef};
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
    pub detached_models:
        HashMap<SessionRef, HashMap<String, Option<crate::answer_labels::StartingModel>>>,
    pub chats: HashMap<SessionRef, agstui_projection::ChatState>,
    pub tabs: TabActivity,
    pub recovery: PromptRecovery,
    pub forks: HashMap<SessionRef, crate::fork_origin::ForkOrigin>,
    pub refresh_metadata: Option<SessionRef>,
    pub(crate) focus_sequence: u64,
    pub(crate) pending_focus: Option<(String, u64)>,
}

impl Screen {
    pub fn known(&self, target: &SessionRef) -> Option<&str> {
        self.chats.get(target)?.title.best()
    }
    pub fn is_closed(&self, target: &SessionRef) -> bool {
        self.chats
            .get(target)
            .is_some_and(agstui_projection::ChatState::closed)
    }
    pub fn is_archived(&self, target: &SessionRef) -> bool {
        self.chats
            .get(target)
            .is_some_and(agstui_projection::ChatState::archived)
    }
    pub fn reopen_request(&self, target: &SessionRef) -> Option<&str> {
        self.chats.get(target)?.reopening()
    }
    pub fn change_availability(
        &mut self,
        target: &SessionRef,
        event: agstui_projection::AvailabilityEvent,
    ) -> bool {
        self.chats.entry(target.clone()).or_default().change(event)
    }
}
