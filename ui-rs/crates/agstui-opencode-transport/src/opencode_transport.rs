use crate::attached_session::Attachment;
use crate::opencode_route_table::json_response;
use agstui_projection::ChatState;

use crate::session_folder::UNREPORTED_FOLDER;
use adapter_api::{
    client::Auth,
    transport::{BoxFuture, Request, Response, Transport},
};
use agentstudio_gateway_contract::{
    session_contract::SessionRef,
    session_list_wire::{ListedSession, SessionListArguments},
};
use agentstudio_link_core::LinkClock;
use agstui_driving_core::{
    DriveEffect, DriveEvent, DrivingCore, GatewayBackendPort, SessionListViewState, run_with_budget,
};
use agstui_projection::ProjectionLimits;
use bytes::Bytes;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{
    Arc, Mutex, MutexGuard,
    atomic::{AtomicU64, Ordering},
};
use tokio::sync::{Notify, broadcast, watch};
use url::Url;

#[path = "sessions/session_directory.rs"]
mod session_directory;
pub use session_directory::LaunchLookup;
#[path = "transport_screen.rs"]
mod transport_screen;
pub(crate) use transport_screen::{Screen, StatusCheck, TabActivity};

/// A foreground route owns this guard from its synchronous selection until
/// focus settles. Cancellation also releases readers of that route.
#[must_use]
pub struct FocusNavigation {
    screen: Arc<Mutex<Screen>>,
    changed: Arc<Notify>,
    sequence: u64,
}

impl Drop for FocusNavigation {
    fn drop(&mut self) {
        let mut state = self
            .screen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state
            .pending_focus
            .as_ref()
            .is_some_and(|(_, seq)| *seq == self.sequence)
        {
            state.pending_focus = None;
            drop(state);
            self.changed.notify_waiters();
        }
    }
}

pub(crate) type ForkEditor = Arc<
    dyn Fn(String, Option<(String, Option<u64>)>) -> tokio::sync::oneshot::Receiver<Option<u64>>
        + Send
        + Sync,
>;
type ChangeListener = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone)]
pub struct SwitchboardTransport {
    pub(crate) backend: Arc<dyn GatewayBackendPort>,
    pub(crate) clock: Arc<dyn LinkClock>,
    pub(crate) next_id: Arc<dyn Fn() -> String + Send + Sync>,
    pub(crate) limits: ProjectionLimits,
    pub(crate) screen: Arc<Mutex<Screen>>,
    pub(crate) fork_editor: Arc<std::sync::OnceLock<ForkEditor>>,
    pub(crate) before_action: Arc<Mutex<Option<ChangeListener>>>,
    pub(crate) on_change: Arc<Mutex<Option<ChangeListener>>>,
    pub(crate) events: broadcast::Sender<Bytes>,
    pub(crate) attached: watch::Sender<Option<(u64, SessionRef)>>,
    pub(crate) follow: Arc<tokio::sync::Mutex<()>>,
    pub(crate) approval_refresh: Arc<tokio::sync::Mutex<()>>,
    pub(crate) start_lock: Arc<tokio::sync::Mutex<()>>,
    pub(crate) list_refresh_lock: Arc<tokio::sync::Mutex<()>>,
    pub(crate) focus_lock: Arc<tokio::sync::Mutex<()>>,
    pub(crate) focus_changed: Arc<Notify>,
    pub(crate) admission_changed: Arc<Notify>,
    initial_workspace_filter: Option<String>,
    /// `--machine` with `--session`: the Mac that holds that one session ID.
    pub(crate) launch_directory: Option<String>,
    pub(crate) launch_machine: Option<(String, String)>,
    serial: Arc<AtomicU64>,
    origin: Url,
}

pub(crate) type Reply = Result<Response, Response>;
pub(crate) fn session_info(session: &ListedSession, execution: Option<&ChatState>) -> Value {
    let title = crate::session_names::display_title(session);
    let registered = session.registered_at_ms.unwrap_or_default();
    let mut info = json!({
        "id":session.session_id, "title":title,
        "projectID":crate::session_folder::UNKNOWN_PROJECT, "location":{"directory":UNREPORTED_FOLDER},
        "time":{"created":registered,"updated":registered}
    });
    crate::usage_readings::Measurements::default().write_session(&mut info);
    if let Some(execution) = execution {
        crate::session_execution::describe(execution, &mut info);
    }
    info
}

impl SwitchboardTransport {
    /// The desktop composition root supplies a fresh UUIDv7 per command or decision.
    pub fn new(
        backend: Arc<dyn GatewayBackendPort>,
        clock: Arc<dyn LinkClock>,
        next_id: Arc<dyn Fn() -> String + Send + Sync>,
        limits: ProjectionLimits,
    ) -> Result<Self, url::ParseError> {
        Ok(Self {
            backend,
            clock,
            next_id,
            limits,
            screen: Arc::default(),
            fork_editor: Arc::default(),
            before_action: Arc::default(),
            on_change: Arc::default(),
            events: broadcast::channel(64).0,
            attached: watch::channel(None).0,
            follow: Arc::default(),
            approval_refresh: Arc::default(),
            start_lock: Arc::default(),
            list_refresh_lock: Arc::default(),
            focus_lock: Arc::default(),
            focus_changed: Arc::default(),
            admission_changed: Arc::default(),
            initial_workspace_filter: None,
            launch_directory: None,
            launch_machine: None,
            serial: Arc::default(),
            origin: Url::parse("http://switchboard.invalid")?,
        })
    }
    pub fn with_workspace_filter(mut self, initial_workspace_filter: Option<String>) -> Self {
        self.initial_workspace_filter = initial_workspace_filter;
        self
    }
    pub fn list_arguments(&self) -> SessionListArguments {
        SessionListArguments {
            workspace_id: self.initial_workspace_filter.clone(),
            ..Default::default()
        }
    }
    pub async fn refresh_sessions(&self) -> bool {
        self.sessions().await.is_ok()
    }
    pub async fn open_session(&self, id: &str) -> bool {
        if !self
            .open_session_with_navigation(id, self.begin_focus_navigation(id))
            .await
        {
            return false;
        }
        self.load_focused_choices(id).await;
        true
    }

    pub(crate) fn reserve_focus(&self, state: &mut Screen, id: &str) -> FocusNavigation {
        state.focus_sequence = state.focus_sequence.wrapping_add(1);
        let sequence = state.focus_sequence;
        let previous = state.pending_focus.replace((id.to_owned(), sequence));
        self.admission_changed.notify_waiters();
        if previous.is_some() {
            self.focus_changed.notify_waiters();
        }
        FocusNavigation {
            screen: self.screen.clone(),
            changed: self.focus_changed.clone(),
            sequence,
        }
    }

    pub(crate) async fn focus_with_navigation(
        &self,
        id: &str,
        navigation: FocusNavigation,
    ) -> bool {
        self.focus_with_navigation_reason(id, navigation)
            .await
            .is_ok()
    }

    pub(crate) async fn focus_with_navigation_reason(
        &self,
        id: &str,
        navigation: FocusNavigation,
    ) -> Result<(), String> {
        let _request = self.focus_lock.lock().await;
        self.focus_checked(id, &navigation)
            .await
            .map(|_| ())
            .map_err(|(_, reason)| reason)
    }

    pub(crate) async fn wait_for_focus(&self, id: &str) {
        loop {
            // Subscribe before checking the condition so a concurrent drop cannot be missed.
            let changed = self.focus_changed.notified();
            if !self
                .lock()
                .pending_focus
                .as_ref()
                .is_some_and(|(target, _)| target == id)
            {
                return;
            }
            changed.await;
        }
    }
    pub async fn refresh_approvals(&self) {
        let _ = self.approvals(false).await;
    }
    pub(crate) fn lock(&self) -> MutexGuard<'_, Screen> {
        self.screen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    pub fn with_driving_core<T>(&self, read: impl FnOnce(&DrivingCore) -> T) -> T {
        read(&self.lock().core)
    }
    /// Shared by all transport clones. The listener may read back the screen.
    pub fn set_on_change(&self, listener: ChangeListener) {
        *self
            .on_change
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(listener);
    }
    pub(crate) fn notify_change(&self) {
        self.admission_changed.notify_waiters();
        let listener = self
            .on_change
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(listener) = listener {
            listener();
        }
    }
    // A failed reply can also change what the plugin displays. Finish the entire
    // update (including any error return) and release the screen before waking it.
    pub(crate) fn update_screen<T>(&self, update: impl FnOnce(&mut Screen) -> T) -> T {
        let result = update(&mut self.lock());
        self.notify_change();
        result
    }
    pub fn relay_closed(&self) {
        let mut screen = self.lock();
        screen.connection.lose(
            self.clock.now_unix_ms(),
            agstui_driving_core::LossCause::Relay,
        );
        let generation = screen.generation;
        self.attached.send_replace(None);
        screen.recovery.recent.clear();
        screen.recovery.changed.notify_one();
        drop(screen);
        let _ = self.apply_event(
            generation,
            agentstudio_gateway_contract::observation_records::SessionObservation::Ended(
                agentstudio_gateway_contract::observation_records::EndReason::Lost,
            ),
        );
        self.notify_change();
    }
    pub fn relay_is_closed(&self) -> bool {
        self.connection().relay_closed()
    }
    pub fn connection(&self) -> agstui_driving_core::ChatConnection {
        self.lock().connection
    }
    pub fn live_revision(&self) -> u64 {
        self.lock().live_revision
    }
    pub fn retry_lost(&self, target: &SessionRef) -> bool {
        let mut state = self.lock();
        if state.connection.relay_closed()
            || state.is_closed(target)
            || state.is_archived(target)
            || state
                .attachment
                .as_ref()
                .is_none_or(|a| a.target != *target || a.projection.revoked())
        {
            return false;
        }
        let generation = state.generation;
        if state.connection.live() {
            state.connection.returning(self.clock.now_unix_ms());
        }
        state.focus_revision = Default::default();
        self.attached
            .send_replace(Some((generation, target.clone())));
        drop(state);
        self.notify_change();
        true
    }
    pub fn set_before_action(&self, listener: ChangeListener) {
        *self
            .before_action
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(listener);
    }
    pub fn lost_at_ms(&self) -> Option<u64> {
        self.connection().since()
    }
    pub fn monotonic_ms(&self) -> u64 {
        self.clock.now().as_millis()
    }
    pub fn backend(&self) -> &Arc<dyn GatewayBackendPort> {
        &self.backend
    }
    pub(crate) fn event(&self, kind: &str, data: Value) -> Bytes {
        self.event_at(kind, data, UNREPORTED_FOLDER)
    }
    pub(crate) fn event_at(&self, kind: &str, data: Value, directory: &str) -> Bytes {
        self.timestamped_event(kind, data, directory, self.clock.now_unix_ms())
    }

    pub(crate) fn timestamped_event(
        &self,
        kind: &str,
        data: Value,
        directory: &str,
        created: u64,
    ) -> Bytes {
        let value = self.event_value(kind, data, directory, created);
        Bytes::from(format!("data: {value}\n\n"))
    }
    pub(crate) fn event_value(
        &self,
        kind: &str,
        data: Value,
        directory: &str,
        created: u64,
    ) -> Value {
        let sequence = self.serial.fetch_add(1, Ordering::Relaxed);
        let mut value = json!({
            "id":format!("evt_{sequence}"), "type":kind,
            "created":created, "location":{"directory":directory}, "data":data
        });
        if matches!(
            kind,
            "session.created"
                | "session.deleted"
                | "session.agent.selected"
                | "session.model.selected"
                | "session.renamed"
                | "session.message.content.updated"
                | "session.tool.input.started"
                | "session.tool.called"
                | "session.tool.success"
                | "session.tool.failed"
                | "session.step.started"
                | "session.text.started"
                | "session.text.ended"
                | "session.step.ended"
                | "session.inbox.enqueued"
                | "session.inbox.cancelled"
                | "session.inbox.delivered"
                | "session.execution.started"
                | "session.execution.succeeded"
                | "session.execution.failed"
                | "session.execution.interrupted"
                | "session.viewed"
        ) && let Some(fields) = value.as_object_mut()
        {
            fields.insert(
                "durable".into(),
                json!({"aggregateID":data.get("sessionID"),"seq":sequence,"version":1}),
            );
        }
        value
    }
    pub(crate) fn emit(&self, kind: &str, data: Value) {
        let _ = self.events.send(self.event(kind, data));
    }
    // OpenCode also reads metadata for sessions outside the active view.
    pub(crate) async fn session_metadata(&self, id: &str) -> Reply {
        let resolved = self.lock().selection.resolve(id);
        let id = resolved.as_str();
        self.wait_for_focus(id).await;
        // Only a list refresh makes the catalog unreadable. Don't queue unrelated
        // metadata behind a foreground focus RPC that also uses focus_lock.
        let snapshot = {
            let state = self.lock();
            if let Some(row) = state.focused_row(id) {
                return Ok(json_response(200, json!({"data":state.listed_info(row)})));
            }
            (!matches!(
                state.core.session_list(),
                SessionListViewState::Loading { .. }
            ))
            .then(|| self.listed_on(&state, id))
        };
        let (_, session) = match snapshot {
            Some(result) => result?,
            None => {
                let _refresh = self.list_refresh_lock.lock().await;
                self.listed(id)?
            }
        };
        Ok(json_response(
            200,
            json!({"data":self.listed_info(&session)}),
        ))
    }

    pub(crate) fn listed_info(&self, session: &ListedSession) -> Value {
        self.lock().listed_info(session)
    }

    #[cfg(test)]
    async fn focus(&self, id: &str, navigation: &FocusNavigation) -> Reply {
        self.focus_checked(id, navigation)
            .await
            .map_err(|(status, reason)| crate::opencode_route_table::refusal(status, &reason))
    }

    async fn focus_checked(
        &self,
        id: &str,
        navigation: &FocusNavigation,
    ) -> Result<Response, (u16, String)> {
        let (target, session) = self.listed_reason(id)?;
        const MAX_FOCUS_CATCHUP: usize = 3;
        let mut effect = {
            let mut state = self.lock();
            // Home can take over while this request waits for the navigation lock.
            if !Arc::ptr_eq(&self.screen, &navigation.screen)
                || state.focus_sequence != navigation.sequence
                || !state
                    .pending_focus
                    .as_ref()
                    .is_some_and(|(target, seq)| target == id && *seq == navigation.sequence)
            {
                return Err((409, "focus unavailable".into()));
            }
            // Reopening an accepted session must not hide its approvals.
            if state.focused.as_ref() == Some(&target)
                && state.core.active_focus() == Some(&target)
                && matches!(state.core.focus_result(), Some(Ok(result)) if result.accepted)
            {
                let info = state.listed_info(&session);
                return Ok(json_response(200, json!({"data":info})));
            }
            state
                .core
                .apply(DriveEvent::FocusSession {
                    target: target.clone(),
                })
                .pop()
        };
        for attempt in 0..MAX_FOCUS_CATCHUP {
            let Some(DriveEffect::FocusSession { arguments, budget }) = effect.take() else {
                return Err((409, "focus unavailable".into()));
            };
            let switch_number = arguments.switch_number;
            let raw_result = run_with_budget(
                self.clock.as_ref(),
                budget,
                self.backend.focus_session(arguments),
            )
            .await;
            let failure_reason = raw_result.as_ref().err().map(focus_failure_reason);
            let result = raw_result.map_err(|error| error.to_string());
            let accepted = {
                let mut state = self.lock();
                state.core.apply(DriveEvent::FocusAnswered {
                    switch_number,
                    result: result.clone(),
                });
                if state.core.active_focus() != Some(&target)
                    || state.core.focus_result() != Some(&result)
                {
                    return Err((409, "focus unavailable".into()));
                }
                match result {
                    Ok(reply) if reply.accepted && reply.current_switch_number == switch_number => {
                        if state.focused.as_ref() != Some(&target) {
                            self.detach_locked(&mut state);
                            state.selection.current = None;
                            state.selection.home_notice = None;
                            state.selection.mode = None;
                            state.selection.workspace = session.workspace_id.clone();
                            state.selection.folder = None;
                            state.selection.last = Some(session.clone());
                            state.focused = Some(target.clone());
                        }
                        true
                    }
                    // Another pane can advance the gateway's counter between attempts.
                    Ok(reply)
                        if !reply.accepted
                            && reply.current_switch_number >= switch_number
                            && attempt + 1 < MAX_FOCUS_CATCHUP =>
                    {
                        effect = state
                            .core
                            .apply(DriveEvent::FocusSession {
                                target: target.clone(),
                            })
                            .pop();
                        false
                    }
                    _ => {
                        drop(state);
                        self.notify_change();
                        let reason = failure_reason
                            .unwrap_or_else(|| "focus was not accepted by the gateway".into());
                        return Err((409, reason));
                    }
                }
            };
            if accepted {
                self.notify_change();
                return Ok(json_response(
                    200,
                    json!({"data":self.listed_info(&session)}),
                ));
            }
        }
        Err((409, "focus was not accepted by the gateway".into()))
    }
}

fn focus_failure_reason(error: &agstui_driving_core::BackendError) -> String {
    match error {
        agstui_driving_core::BackendError::TimedOut { .. } => "focus timed out".into(),
        agstui_driving_core::BackendError::Transport { message } => {
            let trimmed = message.trim();
            if trimmed == "login-required" {
                agstui_projection::router_reason_words::LOGIN_REQUIRED.into()
            } else if trimmed.starts_with('{') {
                agstui_projection::router_reason_words::request_reason(trimmed)
            } else {
                let clean = agstui_projection::SanitizedText::sanitize(trimmed)
                    .as_str()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if clean.is_empty() {
                    "focus unavailable".into()
                } else {
                    clean
                }
            }
        }
    }
}
impl Transport for SwitchboardTransport {
    fn route(&self, _: Url) -> Url {
        self.origin.clone()
    }
    fn endpoint(&self, _: Url, _: Option<&Auth>) -> (Url, Option<Auth>) {
        (self.origin.clone(), None)
    }
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        Box::pin(async move {
            Ok(self
                .dispatch(request)
                .await
                .unwrap_or_else(|response| response))
        })
    }
}
#[cfg(test)]
#[path = "opencode_transport_test.rs"]
pub(crate) mod tests;
