use crate::opencode_route_table::{
    Route, json_response, refusal, route, switch_agent, switch_model,
};
use adapter_api::{
    client::Auth,
    transport::{BoxFuture, Request, Response, Transport},
};
use agentstudio_gateway_contract::{
    session_contract::SessionRef,
    session_list_wire::{ListedSession, SessionListArguments},
    session_read_wire::{DecimalPosition, SearchHitRef},
};
use agentstudio_link_core::LinkClock;
use agstui_driving_core::{
    DriveEffect, DriveEvent, DrivingCore, GatewayBackendPort, SessionListViewState, run_with_budget,
};
use agstui_projection::{ProjectionLimits, SanitizedText, SessionProjection};
use bytes::Bytes;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::{
    Arc, Mutex, MutexGuard,
    atomic::{AtomicU64, Ordering},
};
use tokio::sync::{broadcast, watch};
use url::Url;

pub enum SearchJump {
    Around(SearchHitRef),
    NewestThroughHit(SearchHitRef),
}
pub(crate) struct Attachment {
    pub target: SessionRef,
    pub projection: SessionProjection,
    pub cursor: Option<String>,
    pub newer_cursors: VecDeque<String>,
    pub older_cursors: VecDeque<(String, DecimalPosition)>,
    pub jump: Option<SearchJump>,
}

#[derive(Default)]
pub(crate) struct Screen {
    pub core: DrivingCore,
    pub attachment: Option<Attachment>,
    pub generation: u64,
    pub focus_revision: Arc<()>,
    pub focused: Option<SessionRef>,
}

type ChangeListener = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone)]
pub struct SwitchboardTransport {
    pub(crate) backend: Arc<dyn GatewayBackendPort>,
    pub(crate) clock: Arc<dyn LinkClock>,
    pub(crate) next_id: Arc<dyn Fn() -> String + Send + Sync>,
    pub(crate) limits: ProjectionLimits,
    pub(crate) screen: Arc<Mutex<Screen>>,
    on_change: Arc<Mutex<Option<ChangeListener>>>,
    pub(crate) events: broadcast::Sender<Bytes>,
    pub(crate) attached: watch::Sender<Option<(u64, SessionRef)>>,
    pub(crate) follow: Arc<tokio::sync::Mutex<()>>,
    pub(crate) approval_refresh: Arc<tokio::sync::Mutex<()>>,
    session_navigation: Arc<tokio::sync::Mutex<()>>,
    initial_workspace_filter: Option<String>,
    serial: Arc<AtomicU64>,
    origin: Url,
}

pub(crate) type Reply = Result<Response, Response>;
pub(crate) fn session_info(session: &ListedSession) -> Value {
    json!({
        "id":session.session_id, "title":SanitizedText::sanitize(&session.title).as_str(),
        "projectID":"switchboard", "location":{"directory":"/"},
        "cost":0, "time":{"created":0,"updated":0},
        "tokens":{"input":0,"output":0,"reasoning":0,"cache":{"read":0,"write":0}}
    })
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
            on_change: Arc::default(),
            events: broadcast::channel(64).0,
            attached: watch::channel(None).0,
            follow: Arc::default(),
            approval_refresh: Arc::default(),
            session_navigation: Arc::default(),
            initial_workspace_filter: None,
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
        // A tab mount can refresh the list while requesting focus. Resolve
        // the target only after the refresh has settled, never from stale data.
        let _request = self.session_navigation.lock().await;
        self.focus(id).await.is_ok()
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
    pub fn monotonic_ms(&self) -> u64 {
        self.clock.now().as_millis()
    }
    pub fn backend(&self) -> &Arc<dyn GatewayBackendPort> {
        &self.backend
    }
    pub(crate) fn event(&self, kind: &str, data: Value) -> Bytes {
        let sequence = self.serial.fetch_add(1, Ordering::Relaxed);
        let mut value = json!({
            "id":format!("evt_{sequence}"), "type":kind,
            "created":self.clock.now_unix_ms(), "location":{"directory":"/"}, "data":data
        });
        if matches!(
            kind,
            "session.created"
                | "session.renamed"
                | "session.message.content.updated"
                | "session.step.started"
                | "session.text.started"
                | "session.text.ended"
                | "session.step.ended"
                | "session.inbox.enqueued"
                | "session.inbox.cancelled"
                | "session.inbox.delivered"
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
    pub(crate) fn listed(&self, id: &str) -> Result<(SessionRef, ListedSession), Response> {
        let state = self.lock();
        let SessionListViewState::Loaded { sessions, .. } = state.core.session_list() else {
            return Err(refusal(409, "session list unavailable"));
        };
        let mut matches = sessions.iter().filter(|s| s.session_id == id);
        let session = matches
            .next()
            .ok_or_else(|| refusal(404, "unknown session"))?;
        if matches.next().is_some() {
            return Err(refusal(409, "ambiguous session"));
        }
        let target = SessionRef {
            session_id: id.into(),
            endpoint: session
                .endpoint
                .clone()
                .ok_or_else(|| refusal(409, "missing session endpoint"))?,
        };
        if !target.is_valid() {
            return Err(refusal(400, "invalid session reference"));
        }
        Ok((target, session.clone()))
    }
    async fn sessions(&self) -> Reply {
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
        .await;
        self.update_screen(|state| {
            state.core.apply(DriveEvent::SessionListAnswered {
                generation,
                reply: reply.map_err(|e| e.to_string()),
            });
            if let Some(a) = &state.attachment
                && let Some(title) = a.projection.title()
            {
                state.core.apply_confirmed_title(&a.target, title);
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
            let rows: Vec<_> = sessions.iter().map(session_info).collect();
            for row in &rows {
                self.emit(
                    "session.created",
                    json!({
                        "sessionID":row.get("id"), "projectID":"switchboard",
                        "location":{"directory":"/"}, "slug":row.get("id"),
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
    fn session_metadata(&self, id: &str) -> Reply {
        let (_, session) = self.listed(id)?;
        Ok(json_response(200, json!({"data":session_info(&session)})))
    }

    async fn focus(&self, id: &str) -> Reply {
        let (target, session) = self.listed(id)?;
        const MAX_FOCUS_CATCHUP: usize = 3;
        let mut effect = {
            let mut state = self.lock();
            // Reopening an accepted session must not hide its approvals.
            if state.focused.as_ref() == Some(&target)
                && state.core.active_focus() == Some(&target)
                && matches!(state.core.focus_result(), Some(Ok(result)) if result.accepted)
            {
                return Ok(json_response(200, json!({"data":session_info(&session)})));
            }
            state
                .core
                .apply(DriveEvent::FocusSession {
                    target: target.clone(),
                })
                .pop()
        };
        for attempt in 0..MAX_FOCUS_CATCHUP {
            let Some(DriveEffect::FocusSession { arguments, budget }) = effect else {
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
                        state.focused = Some(target);
                    }
                    drop(state);
                    self.notify_change();
                    return Ok(json_response(200, json!({"data":session_info(&session)})));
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
                }
                _ => {
                    drop(state);
                    self.notify_change();
                    return Err(refusal(409, "focus unavailable"));
                }
            }
        }
        Err(refusal(409, "focus unavailable"))
    }

    async fn dispatch(&self, request: Request) -> Reply {
        let body = request.body.as_deref().unwrap_or_default();
        match route(request.method, request.url.path()) {
            Route::Static(response) => Ok(response),
            Route::Events => Ok(self.event_stream()),
            Route::Sessions => self.sessions().await,
            Route::SessionMetadata(id) => self.session_metadata(id),
            Route::Messages(id) => {
                // Only explicit navigation changes focus. The page checks the active session.
                let cursor = request
                    .url
                    .query_pairs()
                    .find(|(key, _)| key == "cursor")
                    .map(|(_, v)| v.into_owned());
                self.page(id, cursor.as_deref()).await
            }
            Route::SwitchAgent => Ok(switch_agent(body)),
            Route::SwitchModel => Ok(switch_model(body)),
            Route::Prompt(id) => self.command(id, Some(body)).await,
            Route::Inbox(id) => self.inbox(id),
            Route::Action(id, action) => self.session_action(id, action, body).await,
            Route::Approvals { form } => self.approvals(form).await,
            Route::Decision {
                session,
                request,
                form,
            } => self.decide(session, request, form, body).await,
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
mod tests;
