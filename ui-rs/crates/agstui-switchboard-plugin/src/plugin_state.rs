#[path = "command_lifecycle.rs"]
pub(crate) mod command_lifecycle;
#[path = "control_state.rs"]
pub(crate) mod control_state;
use agentstudio_gateway_contract::{
    local_approval_wire::GatewayApprovalAnswer,
    observation_records::{QueuePauseReason, WaitingPromptSummary},
    session_command_wire::SessionCommandStatusArguments,
    session_contract::SessionRef,
    session_list_wire::{ListedSession, SessionListArguments},
    session_read_wire::{SearchArguments, SearchHitRef, SearchReply},
};
use agstui_driving_core::{
    ApprovalSlot, DecisionKey, DrivingCore, PendingDecision, SessionListViewState, TrackedCommand,
};
use agstui_projection::SessionProjection;
use opencode_plugin_abi::Waker;
use std::sync::{Arc, Mutex, MutexGuard};

/// Effects run on the desktop owner's executor. A jump must focus its target
/// before passing the hit to ProjectionStoreBridge::jump.
pub enum PluginAction {
    ShowSessions,
    RefreshSessions,
    RemoveFiles(SessionRef),
    RefreshApprovals(SessionRef, u64),
    RefreshChoices(Option<SessionRef>),
    Focus(ListedSession),
    StartReady {
        alias: String,
        real: String,
    },
    OpenQuestion {
        parent: SessionRef,
        question: String,
    },
    Decide {
        key: DecisionKey,
        answer: GatewayApprovalAnswer,
    },
    RetryPendingDecision(PendingDecision),
    Interrupt {
        target: SessionRef,
        turn_id: String,
    },
    CheckCommandStatus(SessionCommandStatusArguments),
    Search {
        generation: u64,
        arguments: SearchArguments,
    },
    /// The words changed, so nobody wants the search on its way.
    CancelSearch,
    Around {
        target: SessionRef,
        hit: SearchHitRef,
    },
    NewestThroughHit {
        target: SessionRef,
        hit: SearchHitRef,
    },
    JumpLatest(SessionRef),
    Reconnect(SessionRef),
}

#[derive(Clone)]
pub struct ActiveSession {
    pub target: SessionRef,
    pub approvals: Option<ApprovalSlot>,
    pub closed: bool,
    pub archived: bool,
    pub approvals_slow: bool,
    pub connection: agstui_driving_core::ChatConnection,
    pub live_revision: u64,
    pub transcript_ready: bool,
    pub pending: Vec<PendingDecision>,
    pub commands: Vec<TrackedCommand>,
    pub catalog_notice: Option<String>,
    pub unreadable_waiting: Option<std::num::NonZeroU32>,
    pub waiting_prompts: Vec<WaitingPromptSummary>,
    pub queue_paused: Option<QueuePauseReason>,
    pub turn_unresolved: bool,
    pub running_turn_id: Option<String>,
    pub newer_trimmed: bool,
    pub newest_too_large: bool,
}

#[derive(Clone)]
pub struct ScreenSnapshot {
    pub account: Option<(String, bool)>,
    pub account_progress: Option<(String, bool)>,
    pub confirmed_returns: std::collections::BTreeSet<String>,
    pub background: std::collections::HashMap<SessionRef, agstui_driving_core::TabMark>,
    pub fork_parent: Option<ListedSession>,
    pub admission_notice: Option<(String, &'static str)>,
    pub send_block: Option<&'static str>,
    pub can_remove_files: bool,
    pub file_line: Option<String>,
    pub recovery_notice: Option<String>,
    pub mode_wait: Option<&'static str>,
    pub empty_home_catalogs: Vec<&'static str>,
    pub start_location: Option<String>,
    pub workspace_name: Option<String>,
    pub home_notice: Option<String>,
    pub closed_relay_at_ms: Option<u64>,
    pub sessions: SessionListViewState,
    pub filters: SessionListArguments,
    pub machine_filter: Option<String>,
    pub active: Option<ActiveSession>,
}

impl Default for ScreenSnapshot {
    fn default() -> Self {
        Self {
            confirmed_returns: Default::default(),
            background: Default::default(),
            account: None,
            account_progress: None,
            fork_parent: None,
            admission_notice: None,
            send_block: None,
            can_remove_files: false,
            file_line: None,
            recovery_notice: None,
            mode_wait: None,
            empty_home_catalogs: Vec::new(),
            start_location: None,
            workspace_name: None,
            home_notice: None,
            closed_relay_at_ms: None,
            sessions: SessionListViewState::Idle,
            filters: Default::default(),
            machine_filter: None,
            active: None,
        }
    }
}

impl ScreenSnapshot {
    pub fn set_background(
        &mut self,
        marks: std::collections::HashMap<SessionRef, agstui_driving_core::TabMark>,
    ) {
        self.background = marks;
        if let SessionListViewState::Loaded { sessions, .. } = &mut self.sessions {
            sessions.sort_by_key(|s| {
                tab_mark(&self.background, s) != Some(agstui_driving_core::TabMark::Waiting)
            });
        }
    }
    pub(crate) fn waiting_line(&self) -> Option<String> {
        let SessionListViewState::Loaded { sessions, .. } = &self.sessions else {
            return None;
        };
        let mut waiting = sessions.iter().filter(|s| {
            tab_mark(&self.background, s) == Some(agstui_driving_core::TabMark::Waiting)
        });
        let first = waiting.next()?;
        let more = waiting.count();
        if more == 0 {
            Some(format!(
                "“{}” needs you",
                agstui_projection::SanitizedText::sanitize(&first.title).as_str()
            ))
        } else {
            Some(format!("{} chats need you", more + 1))
        }
    }
    pub fn from_core(core: &DrivingCore) -> Self {
        Self::from_filtered_core(core, Default::default(), None)
    }
    pub fn from_filtered_core(
        core: &DrivingCore,
        filters: SessionListArguments,
        machine_filter: Option<String>,
    ) -> Self {
        let accepted = core
            .active_focus()
            .filter(|_| matches!(core.focus_result(),Some(Ok(result)) if result.accepted));
        Self::from_accepted_focus(core, filters, machine_filter, accepted)
    }
    pub fn from_accepted_focus(
        core: &DrivingCore,
        filters: SessionListArguments,
        machine_filter: Option<String>,
        accepted: Option<&SessionRef>,
    ) -> Self {
        let confirmed_returns = accepted
            .map(|t| core.writing().confirmed_operations(t))
            .unwrap_or_default();
        let active = accepted.map(|target| ActiveSession {
            target: target.clone(),
            approvals: core.approvals(target).cloned(),
            closed: false,
            archived: false,
            approvals_slow: false,

            connection: Default::default(),
            live_revision: 0,
            transcript_ready: false,
            pending: core
                .pending_decisions()
                .values()
                .filter(|p| p.key.target == *target)
                .cloned()
                .collect(),
            commands: core
                .commands()
                .values()
                .filter(|c| c.target == *target)
                .map(|command| {
                    let mut projected = command.clone();
                    if confirmed_returns.contains(&command.command_id) {
                        projected.returned_text = None;
                    }
                    projected
                })
                .collect(),
            catalog_notice: None,

            unreadable_waiting: None,
            waiting_prompts: vec![],
            queue_paused: None,
            turn_unresolved: false,
            running_turn_id: None,
            newer_trimmed: false,
            newest_too_large: false,
        });
        Self {
            confirmed_returns,
            background: Default::default(),
            account: None,
            account_progress: None,
            fork_parent: None,
            admission_notice: None,
            send_block: None,
            can_remove_files: false,
            file_line: None,
            recovery_notice: None,
            mode_wait: None,
            empty_home_catalogs: Vec::new(),
            start_location: None,
            workspace_name: None,
            home_notice: None,
            closed_relay_at_ms: None,
            sessions: core.session_list().clone(),
            active,
            filters,
            machine_filter,
        }
    }

    pub fn apply_projection(&mut self, projection: &SessionProjection) {
        if projection.revoked() {
            self.active = None;
        } else if let Some(active) = &mut self.active {
            if !projection.needs_fresh_cut()
                && (projection.as_of().is_some()
                    || projection.newest_too_large() && !projection.approvals_fenced())
            {
                active.running_turn_id = projection.running_turn_id().map(str::to_owned);
                active.unreadable_waiting = projection.unreadable_waiting;
                active.waiting_prompts = projection.waiting_prompts().to_vec();
                active.queue_paused = projection.queue_paused();
            } else {
                active.running_turn_id = None;
                active.waiting_prompts.clear();
                active.unreadable_waiting = None;
                active.queue_paused = None;
            }
            active.turn_unresolved = projection.turn_unresolved();
            active.transcript_ready = !projection.approvals_fenced();
            active.newest_too_large = projection.newest_too_large();
            active.newer_trimmed = projection.newer_trimmed();
        }
    }
}

#[derive(Default)]
pub(crate) enum SearchState {
    #[default]
    Idle,
    Loading {
        generation: u64,
    },
    Ready(SearchReply),
    Error(String),
}

pub enum StopProgress {
    Failed(&'static str),
    Waiting,
    Ended,
    Changed,
}
enum WaitReason {
    Machine(String),
    Stop,
}
struct WaitingPrompt {
    ticket: Arc<()>,
    session: Option<String>,
    reason: WaitReason,
}

#[derive(Default)]
pub(crate) struct Interaction {
    waiting: Option<WaitingPrompt>,
    pub(crate) refusal: Option<crate::prompt_reason::PromptReason>,
    pub(crate) restored_pull_backs: std::collections::BTreeSet<String>,
    pub query: String,
    pub search: SearchState,
    pub generation: u64,
    pub published_controls: control_state::PublishedControls,
    pub armed: Option<crate::interrupt_gesture::FirstPress>,
    pub interrupted: Option<(SessionRef, String)>,
    pub questions: std::collections::HashSet<SessionRef>,
    pub checking_approvals: Option<SessionRef>,
    pub waker: Option<Waker>,
    refusals: std::collections::BTreeMap<DecisionKey, String>,
}

type ReturnWriting = dyn Fn(&SessionRef, &str, String) + Send + Sync;
pub struct SwitchboardPluginState {
    pub(crate) return_writing: Option<Box<ReturnWriting>>,
    before_action: Option<Box<dyn Fn() + Send + Sync>>,
    pub(crate) wake_after: Option<Box<dyn Fn(u64, Waker) + Send + Sync>>,
    pub(crate) clock: Option<Box<dyn Fn() -> u64 + Send + Sync>>,
    snapshot: Box<dyn Fn() -> ScreenSnapshot + Send + Sync>,
    dispatch: Box<dyn Fn(PluginAction) + Send + Sync>,
    interaction: Mutex<Interaction>,
}

impl SwitchboardPluginState {
    pub fn new(
        snapshot: impl Fn() -> ScreenSnapshot + Send + Sync + 'static,
        dispatch: impl Fn(PluginAction) + Send + Sync + 'static,
    ) -> Self {
        Self {
            before_action: None,
            return_writing: None,
            clock: None,
            wake_after: None,
            snapshot: Box::new(snapshot),
            dispatch: Box::new(dispatch),
            interaction: Mutex::default(),
        }
    }

    /// The desktop owns the concrete transport so its TLS stack never enters
    /// the plugin SDK dependency graph. Read under the transport's own locks.
    pub fn from_transport<T: Send + Sync + 'static>(
        transport: Arc<T>,
        read: impl Fn(&T) -> ScreenSnapshot + Send + Sync + 'static,
        dispatch: impl Fn(&T, PluginAction) + Send + Sync + 'static,
    ) -> Self {
        let reader = transport.clone();
        Self::new(
            move || read(&reader),
            move |action| dispatch(&transport, action),
        )
    }
    #[must_use]
    pub fn with_return_writer(
        mut self,
        writer: impl Fn(&SessionRef, &str, String) + Send + Sync + 'static,
    ) -> Self {
        self.return_writing = Some(Box::new(writer));
        self
    }

    #[must_use]
    pub fn with_notice_timer(mut self, wake: impl Fn(u64, Waker) + Send + Sync + 'static) -> Self {
        self.wake_after = Some(Box::new(wake));
        self
    }
    #[must_use]
    pub fn with_clock(mut self, now: impl Fn() -> u64 + Send + Sync + 'static) -> Self {
        self.clock = Some(Box::new(now));
        self
    }
    #[must_use]
    pub fn with_action_hook(mut self, hook: impl Fn() + Send + Sync + 'static) -> Self {
        self.before_action = Some(Box::new(hook));
        self
    }
    pub(crate) fn begin_action(&self) {
        if let Some(hook) = &self.before_action {
            hook();
        }
    }
    pub fn show_prompt_wait(&self, session: Option<String>, mac: String) -> Arc<()> {
        self.begin_wait(session, WaitReason::Machine(mac))
    }
    pub fn stopping_turn(&self, id: &str) -> Option<(String, String)> {
        let active = self
            .snapshot()
            .active
            .filter(|a| a.target.session_id == id)?;
        let turn = active.running_turn_id?;
        active
            .commands
            .iter()
            .find(|c| {
                c.stopping_turn(&active.target, Some(&turn)) && !command_lifecycle::stop_failed(c)
            })
            .map(|c| (turn, c.command_id.clone()))
    }
    pub fn stop_progress(&self, id: &str, turn: &str, command_id: &str) -> StopProgress {
        let Some(active) = self.snapshot().active.filter(|a| {
            a.target.session_id == id
                && a.connection.live()
                && a.transcript_ready
                && !a.turn_unresolved
        }) else {
            return StopProgress::Changed;
        };
        if let Some(command) = active
            .commands
            .iter()
            .find(|c| c.command_id == command_id && c.target == active.target)
            && command_lifecycle::stop_failed(command)
        {
            return StopProgress::Failed(command_lifecycle::stop_reason(command));
        }
        match active.running_turn_id.as_deref() {
            None => StopProgress::Ended,
            Some(current) if current == turn => StopProgress::Waiting,
            Some(_) => StopProgress::Changed,
        }
    }
    pub fn show_stop_wait(&self, id: String) -> Arc<()> {
        self.begin_wait(Some(id), WaitReason::Stop)
    }
    fn begin_wait(&self, session: Option<String>, reason: WaitReason) -> Arc<()> {
        let ticket = Arc::new(());
        self.interaction().waiting = Some(WaitingPrompt {
            ticket: ticket.clone(),
            session,
            reason,
        });
        self.refresh();
        ticket
    }
    pub fn waiting_for_prompt(&self, ticket: &Arc<()>) -> bool {
        let closed = self.snapshot().closed_relay_at_ms.is_some();
        self.interaction().waiting.as_ref().is_some_and(|wait| {
            Arc::ptr_eq(ticket, &wait.ticket) && (wait.session.is_some() || !closed)
        })
    }
    pub fn end_prompt_wait(&self, ticket: Option<&Arc<()>>) -> bool {
        let ended = self
            .interaction()
            .waiting
            .take_if(|wait| ticket.is_none_or(|ticket| Arc::ptr_eq(ticket, &wait.ticket)))
            .is_some();
        if ended {
            self.refresh();
        }
        ended
    }
    pub(crate) fn prompt_wait_line(&self, session: Option<&str>, width: u16) -> Option<String> {
        if session.is_none() && self.snapshot().closed_relay_at_ms.is_some() {
            return None;
        }
        let interaction = self.interaction();
        let waiting = interaction
            .waiting
            .as_ref()
            .filter(|wait| wait.session.as_deref() == session)?;
        let WaitReason::Machine(mac) = &waiting.reason else {
            return Some("Waiting for the stop · Esc keeps the text".into());
        };
        let mac = agstui_projection::SanitizedText::sanitize(mac);
        let name = mac.as_str();
        Some(if width <= 48 {
            format!("Waiting for {name} …")
        } else {
            format!("Waiting for {name}. Your prompt goes out then.")
        })
    }
    pub fn reset_interrupt(&self) -> bool {
        self.interaction().armed.take().is_some()
    }
    pub(crate) fn snapshot(&self) -> ScreenSnapshot {
        (self.snapshot)()
    }
    pub(crate) fn send(&self, action: PluginAction) {
        (self.dispatch)(action)
    }
    pub(crate) fn interaction(&self) -> MutexGuard<'_, Interaction> {
        self.interaction
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    /// Notify the host after the desktop applies a transport reply.
    pub fn refresh(&self) {
        let wake = self.interaction().waker.clone();
        if let Some(wake) = wake {
            wake.wake();
        }
    }
    pub fn finish_decision(
        &self,
        key: DecisionKey,
        reply: &agentstudio_gateway_contract::local_approval_wire::ApprovalDecideReply,
    ) {
        use agentstudio_gateway_contract::local_approval_wire::ApprovalDecideReply as Reply;
        let mut ui = self.interaction();
        match reply {
            Reply::Invalid { reason }
            | Reply::OperationConflict { reason }
            | Reply::NotVisible { reason } => {
                let safe = agstui_projection::SanitizedText::escape_controls(reason);
                ui.refusals
                    .insert(key, format!("Decision refused: {}", safe.as_str()));
            }
            _ => {
                ui.refusals.remove(&key);
            }
        }
        drop(ui);
        self.refresh();
    }
    pub(crate) fn has_refusal(&self, key: &DecisionKey) -> bool {
        self.interaction().refusals.contains_key(key)
    }
    pub(crate) fn take_refusal(&self, key: &DecisionKey) -> Option<String> {
        self.interaction().refusals.remove(key)
    }
    pub fn finish_search(&self, generation: u64, result: Result<SearchReply, String>) {
        let mut ui = self.interaction();
        if matches!(ui.search, SearchState::Loading { generation: g } if g == generation) {
            ui.search = match result {
                Ok(reply) => SearchState::Ready(reply),
                Err(error) => SearchState::Error(error),
            };
            drop(ui);
            self.refresh();
        }
    }
    /// Release the local reservation after the transport records the command
    /// or rejects admission. The core still guards unresolved interrupts.
    pub fn finish_interrupt(&self, target: &SessionRef, turn_id: &str) {
        let mut ui = self.interaction();
        if ui
            .interrupted
            .as_ref()
            .is_some_and(|(t, id)| t == target && id == turn_id)
        {
            ui.interrupted = None;
            drop(ui);
            self.refresh();
        }
    }
    pub fn asking_question(&self, id: &str) -> bool {
        self.interaction()
            .questions
            .iter()
            .any(|t| t.session_id == id)
    }
    pub fn finish_question(&self, parent: &SessionRef) {
        self.interaction().questions.remove(parent);
    }
    pub fn finish_approval_check(&self, target: &SessionRef) {
        self.interaction()
            .checking_approvals
            .take_if(|current| current == target);
        self.refresh();
    }
}
impl ActiveSession {
    pub(crate) fn has_waiting_prompts(&self) -> bool {
        !self.waiting_prompts.is_empty() || self.unreadable_waiting.is_some()
    }

    pub fn approvals_paused(&self) -> bool {
        !self.connection.live() || !self.transcript_ready
    }
}

pub(crate) fn tab_mark(
    marks: &std::collections::HashMap<SessionRef, agstui_driving_core::TabMark>,
    row: &ListedSession,
) -> Option<agstui_driving_core::TabMark> {
    marks
        .get(&SessionRef {
            endpoint: row.endpoint.clone()?,
            session_id: row.session_id.clone(),
        })
        .copied()
}
