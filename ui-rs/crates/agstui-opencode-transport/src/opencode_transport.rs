use crate::attached_session::Attachment;
use crate::execution_record::SessionExecution;
use crate::opencode_route_table::{json_response, refusal};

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
use agstui_projection::{ProjectionLimits, SanitizedText};
use bytes::Bytes;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{
    Arc, Mutex, MutexGuard,
    atomic::{AtomicU64, Ordering},
};
use tokio::sync::{Notify, broadcast, watch};
use url::Url;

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
    /// Titles the user set here. A provider replaying its own title cannot replace them.
    pub manual_titles: HashMap<SessionRef, String>,
    pub archived: std::collections::HashSet<SessionRef>,
    pub(crate) focus_sequence: u64,
    pub(crate) pending_focus: Option<(String, u64)>,
}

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

type ChangeListener = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone)]
pub struct SwitchboardTransport {
    pub(crate) backend: Arc<dyn GatewayBackendPort>,
    pub(crate) clock: Arc<dyn LinkClock>,
    pub(crate) next_id: Arc<dyn Fn() -> String + Send + Sync>,
    pub(crate) limits: ProjectionLimits,
    pub(crate) screen: Arc<Mutex<Screen>>,
    pub(crate) before_action: Arc<Mutex<Option<ChangeListener>>>,
    pub(crate) on_change: Arc<Mutex<Option<ChangeListener>>>,
    pub(crate) events: broadcast::Sender<Bytes>,
    pub(crate) attached: watch::Sender<Option<(u64, SessionRef)>>,
    pub(crate) follow: Arc<tokio::sync::Mutex<()>>,
    pub(crate) approval_refresh: Arc<tokio::sync::Mutex<()>>,
    pub(crate) start_lock: Arc<tokio::sync::Mutex<()>>,
    pub(crate) session_navigation: Arc<tokio::sync::Mutex<()>>,
    pub(crate) focus_changed: Arc<Notify>,
    initial_workspace_filter: Option<String>,
    /// `--machine` with `--session`: the Mac that holds that one session ID.
    pub(crate) launch_directory: Option<String>,
    pub(crate) launch_machine: Option<(String, String)>,
    serial: Arc<AtomicU64>,
    origin: Url,
}

pub(crate) type Reply = Result<Response, Response>;
pub(crate) fn session_info(session: &ListedSession, execution: Option<&SessionExecution>) -> Value {
    let title = SanitizedText::sanitize(&session.title);
    let title = if title.as_str().trim().is_empty() {
        SanitizedText::short_id(&session.session_id).unwrap_or_else(|| "Session".into())
    } else {
        title.as_str().to_owned()
    };
    let mut info = json!({
        "id":session.session_id, "title":title,
        "projectID":"switchboard", "location":{"directory":UNREPORTED_FOLDER},
        "cost":0, "time":{"created":0,"updated":0},
        "tokens":{"input":0,"output":0,"reasoning":0,"cache":{"read":0,"write":0}}
    });
    if let Some(execution) = execution {
        execution.describe(&mut info);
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
            before_action: Arc::default(),
            on_change: Arc::default(),
            events: broadcast::channel(64).0,
            attached: watch::channel(None).0,
            follow: Arc::default(),
            approval_refresh: Arc::default(),
            start_lock: Arc::default(),
            session_navigation: Arc::default(),
            focus_changed: Arc::default(),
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
    /// Resolves `session` only on `machine`, so a session with the same ID on another Mac is
    /// never opened in its place. Other sessions resolve as listed.
    pub fn with_launch_machine(mut self, session: Option<String>, machine: Option<String>) -> Self {
        self.launch_machine = session.zip(machine);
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
        // A tab mount can refresh the list while requesting focus. Resolve
        // the target only after the refresh has settled, never from stale data.
        let _request = self.session_navigation.lock().await;
        self.focus(id, &navigation).await.is_ok()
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
        let at = screen
            .attachment
            .as_ref()
            .and_then(|a| a.lost_at_ms)
            .unwrap_or_else(|| self.clock.now_unix_ms());
        screen.relay_lost = Some(at);
        if let Some(a) = screen.attachment.as_mut() {
            a.lost_at_ms = Some(at);
        }
        let generation = screen.generation;
        self.attached.send_replace(None);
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
        self.lock().relay_lost.is_some()
    }
    pub fn retry_lost(&self, target: &SessionRef) -> bool {
        if self.relay_is_closed() {
            return false;
        }
        let state = self.lock();
        if !state
            .attachment
            .as_ref()
            .is_some_and(|a| &a.target == target && a.lost_at_ms.is_some())
        {
            return false;
        }
        self.attached
            .send_replace(Some((state.generation, target.clone())));
        true
    }
    pub fn set_before_action(&self, listener: ChangeListener) {
        *self
            .before_action
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(listener);
    }
    pub fn lost_at_ms(&self) -> Option<u64> {
        let screen = self.lock();
        screen
            .relay_lost
            .or_else(|| screen.attachment.as_ref()?.lost_at_ms)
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
        let sequence = self.serial.fetch_add(1, Ordering::Relaxed);
        let mut value = json!({
            "id":format!("evt_{sequence}"), "type":kind,
            "created":self.clock.now_unix_ms(), "location":{"directory":directory}, "data":data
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
        Bytes::from(format!("data: {value}\n\n"))
    }
    pub(crate) fn emit(&self, kind: &str, data: Value) {
        let _ = self.events.send(self.event(kind, data));
    }
    pub(crate) async fn sessions(&self) -> Reply {
        let _refresh = self.session_navigation.lock().await;
        let Some(DriveEffect::ListSessions {
            generation,
            arguments,
            budget,
        }) = self
            .lock()
            .core
            .apply(DriveEvent::RequestSessionList {
                arguments: self.list_arguments(),
                now_ms: self.clock.now_unix_ms(),
            })
            .pop()
        else {
            return Err(refusal(409, "list rejected"));
        };
        let reply = run_with_budget(
            self.clock.as_ref(),
            budget,
            self.backend.list_sessions(arguments),
        )
        .await
        .map(crate::client_selection::with_machine_labels);
        self.update_screen(|state| {
            let directory = reply
                .as_ref()
                .ok()
                .map(|list| (list.machines.clone(), list.workspaces.clone()));
            state.core.apply(DriveEvent::SessionListAnswered {
                generation,
                reply: reply.map_err(|e| e.to_string()),
            });
            if let Some(a) = &state.attachment
                && let Some(title) = a.projection.title()
            {
                state.core.apply_confirmed_title(&a.target, title);
            }
            // The list and a provider replay can both carry a stale title. The user's wins.
            for (target, title) in &state.manual_titles {
                state.core.apply_confirmed_title(target, title);
            }
            let SessionListViewState::Loaded {
                sessions,
                partial,
                generation: current,
                ..
            } = state.core.session_list()
            else {
                return Err(refusal(502, "session list unavailable"));
            };
            if *current != generation {
                return Err(refusal(409, "superseded list"));
            }
            if let Some((machines, workspaces)) = directory {
                state.selection.machines = machines;
                state.selection.workspaces = workspaces;
            }
            let rows: Vec<_> = sessions.iter().map(|s| state.listed_info(s)).collect();
            state.archived.extend(
                sessions
                    .iter()
                    .filter(|s| s.session_state.as_deref() == Some("ended"))
                    .filter_map(|s| {
                        Some(SessionRef {
                            endpoint: s.endpoint.clone()?,
                            session_id: s.session_id.clone(),
                        })
                    }),
            );
            for row in &rows {
                if state.selection.alias.as_ref().is_some_and(|(_, real)| {
                    row.get("id").and_then(Value::as_str) == Some(real.session_id.as_str())
                }) {
                    continue;
                }
                self.emit(
                    "session.created",
                    json!({
                        "sessionID":row.get("id"), "projectID":"switchboard",
                        "location":row.get("location"), "slug":row.get("id"),
                        "title":row.get("title"), "version":"1"
                    }),
                );
            }
            Ok(json_response(
                200,
                json!({"data":rows,"cursor":{},"partial":partial}),
            ))
        })
    }

    // OpenCode also reads metadata for sessions outside the active view.
    pub(crate) async fn session_metadata(&self, id: &str) -> Reply {
        let resolved = self.lock().selection.resolve(id);
        let id = resolved.as_str();
        self.wait_for_focus(id).await;
        // Only a list refresh makes the catalog unreadable. Don't queue unrelated
        // metadata behind a foreground focus RPC that also uses session_navigation.
        let snapshot = {
            let state = self.lock();
            (!matches!(
                state.core.session_list(),
                SessionListViewState::Loading { .. }
            ))
            .then(|| self.listed_on(&state, id))
        };
        let (_, session) = match snapshot {
            Some(result) => result?,
            None => {
                let _refresh = self.session_navigation.lock().await;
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

    async fn focus(&self, id: &str, navigation: &FocusNavigation) -> Reply {
        let (target, session) = self.listed(id)?;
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
                return Err(refusal(409, "focus unavailable"));
            }
            // Reopening an accepted session must not hide its approvals.
            if state.focused.as_ref() == Some(&target)
                && state.core.active_focus() == Some(&target)
                && matches!(state.core.focus_result(), Some(Ok(result)) if result.accepted)
            {
                let info = session_info(&session, state.executions.get(id));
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
                return Err(refusal(409, "focus unavailable"));
            };
            let switch_number = arguments.switch_number;
            let result = run_with_budget(
                self.clock.as_ref(),
                budget,
                self.backend.focus_session(arguments),
            )
            .await
            .map_err(|error| error.to_string());
            let accepted = {
                let mut state = self.lock();
                state.core.apply(DriveEvent::FocusAnswered {
                    switch_number,
                    result: result.clone(),
                });
                if state.core.active_focus() != Some(&target)
                    || state.core.focus_result() != Some(&result)
                {
                    return Err(refusal(409, "focus unavailable"));
                }
                match result {
                    Ok(reply) if reply.accepted && reply.current_switch_number == switch_number => {
                        if state.focused.as_ref() != Some(&target) {
                            self.detach_locked(&mut state);
                            state.selection.current = None;
                            state.selection.catalog_notice = None;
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
                        return Err(refusal(409, "focus unavailable"));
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
        Err(refusal(409, "focus unavailable"))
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
