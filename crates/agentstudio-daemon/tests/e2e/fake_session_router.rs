//! A fake Router serving `/mcp/session` on loopback HTTP/1.1 (mac-cutover/DEL-15's
//! contract at 43cb9f7dc): `tools/call` for the page and search read tools
//! answered as JSON-RPC results, and `session_read_follow` as a server-sent
//! event stream of `notifications/switchboard/session_follow_frame` frames with
//! the end frame as the call's result.
//!
//! It verifies every `Authorization: SwitchboardTicket` itself with Central's
//! keys and fences as it holds them (R2), keys page pins by the caller's
//! `mcp-session-id` reader, records every call and every call whose connection
//! went before it answered (M10, R9), can hold page replies until released,
//! pushes saved events and unsaved live text to open follows on command, and
//! restarts on the same port. It stands in for the Router's contract only.

use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use agentstudio_link_core::AuthorityFenceState;
use agentstudio_link_quiche::{LinkClock, TokioLinkClock};
use bytes::Bytes;
use http_body_util::combinators::BoxBody;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use switchboard_session_payloads::Item;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use workspace_ids::HistoryId;

use crate::central_ticket_fixture::RouterChecks;
use crate::fake_router_calls::{answer, notification};
use crate::fake_router_sessions::{FakeSession, event_frame, open_text_frame, text_addition_frame};
use crate::live_link_scene::OUTCOME_LIMIT;

pub type RouterBody = BoxBody<Bytes, Infallible>;

/// Deliberate wrong builds of the read path behind the daemon.
#[derive(Clone, Copy, Debug, Default)]
pub struct RouterFaults {
    pub first_catalog: bool,
    pub append_loss: Option<crate::upload_resume::AppendLoss>,
    /// Every page holds the session's whole history, whatever was asked.
    pub whole_history_pages: bool,
    /// After a restart, every follow position is refused as start-again,
    /// a saved history's too.
    pub restart_starts_again: bool,
}

/// One call the fake Router got.
#[derive(Clone, Debug)]
pub struct RouterCall {
    pub tool: String,
    pub reader: String,
    pub session_id: Option<String>,
    pub admitted: bool,
    /// The call's arguments, as sent.
    pub arguments: String,
}

/// What a wait can read of the fake Router.
#[derive(Clone, Debug, Default)]
pub struct RouterSnapshot {
    pub status_requests: usize,
    pub catalog_requests: usize,
    pub upload: crate::upload_resume::UploadTrace,
    pub calls: Vec<RouterCall>,
    pub dropped_calls: u64,
    pub follows_dropped: u64,
    pub open_follows: Vec<String>,
    pub holding_pages: u64,
    pub holding_searches: u64,
}

impl RouterSnapshot {
    pub fn calls_of(&self, tool: &str) -> Vec<&RouterCall> {
        self.calls.iter().filter(|call| call.tool == tool).collect()
    }
}

/// A page pin, held for the reader it was issued to.
pub struct Pin {
    pub reader: String,
    pub session_id: String,
    pub history_id: HistoryId,
    pub as_of: u64,
}

/// One open follow.
pub struct Follower {
    pub id: u64,
    pub session_id: String,
    pub next_ordinal: u64,
    pub sink: mpsc::UnboundedSender<Bytes>,
}

/// Everything the fake Router holds.
pub struct RouterState {
    pub sessions: BTreeMap<String, FakeSession>,
    pub checks: RouterChecks,
    pub machine_id: workspace_ids::MachineId,
    pub pins: HashMap<String, Pin>,
    pub next_name: u16,
    pub follows: Vec<Follower>,
    pub next_follow: u64,
    pub restarts: u16,
    pub faults: RouterFaults,
    pub seen: RouterSnapshot,
}

/// The fake Router's state, shared by its connections.
pub struct Shared {
    state: Mutex<RouterState>,
    changed: watch::Sender<u64>,
    pub hold: watch::Sender<bool>,
    pub hold_search: watch::Sender<bool>,
}

impl Shared {
    /// Changes the state and wakes whoever waits on it.
    pub fn with<T>(&self, change: impl FnOnce(&mut RouterState) -> T) -> T {
        let value = {
            let mut state = self.state.lock().unwrap();
            let value = change(&mut state);
            state.seen.open_follows = state
                .follows
                .iter()
                .map(|follower| follower.session_id.clone())
                .collect();
            value
        };
        self.changed.send_modify(|count| *count += 1);
        value
    }
}

struct ServerTasks {
    accept: JoinHandle<()>,
    connections: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl ServerTasks {
    fn stop(&self) {
        self.accept.abort();
        for connection in self.connections.lock().unwrap().drain(..) {
            connection.abort();
        }
    }

    async fn stop_and_wait(self) {
        self.accept.abort();
        // Let the accept loop register any connection it already accepted.
        let _ = self.accept.await;
        let connections = std::mem::take(&mut *self.connections.lock().unwrap());
        for handle in &connections {
            handle.abort();
        }
        for handle in connections {
            let _ = handle.await;
        }
    }
}

/// The fake Router on loopback.
pub struct FakeSessionRouter {
    pub address: SocketAddr,
    /// The one listening socket, kept across restarts (see `restart`).
    listener: Arc<TcpListener>,
    shared: Arc<Shared>,
    server: Mutex<Option<ServerTasks>>,
    guard: TokioLinkClock,
}

impl Drop for FakeSessionRouter {
    fn drop(&mut self) {
        if let Some(server) = self.server.lock().unwrap().take() {
            server.stop();
        }
    }
}

impl FakeSessionRouter {
    pub async fn start(
        sessions: Vec<FakeSession>,
        checks: RouterChecks,
        machine_id: &str,
        faults: RouterFaults,
        guard: TokioLinkClock,
    ) -> Self {
        let state = RouterState {
            sessions: sessions
                .into_iter()
                .map(|session| (session.session_id.clone(), session))
                .collect(),
            checks,
            machine_id: machine_id.parse().unwrap(),
            pins: HashMap::new(),
            next_name: 1,
            follows: Vec::new(),
            next_follow: 1,
            restarts: 0,
            faults,
            seen: RouterSnapshot::default(),
        };
        let shared = Arc::new(Shared {
            state: Mutex::new(state),
            changed: watch::channel(0).0,
            hold: watch::channel(false).0,
            hold_search: watch::channel(false).0,
        });
        let listener = Arc::new(TcpListener::bind("127.0.0.1:0").await.unwrap());
        let address = listener.local_addr().unwrap();
        let server = serve(listener.clone(), shared.clone());
        Self {
            address,
            listener,
            shared,
            server: Mutex::new(Some(server)),
            guard,
        }
    }

    pub fn snapshot(&self) -> RouterSnapshot {
        self.shared.state.lock().unwrap().seen.clone()
    }

    /// The items the Router holds for `session_id`, as it encodes them.
    pub fn items(&self, session_id: &str) -> Vec<Item> {
        self.shared.state.lock().unwrap().sessions[session_id]
            .items
            .clone()
    }

    /// Waits until `condition` holds of what the Router has seen; a hang past
    /// the guard fails.
    pub async fn wait_for(&self, what: &str, condition: impl Fn(&RouterSnapshot) -> bool) {
        let mut changed = self.shared.changed.subscribe();
        let mut guard = self
            .guard
            .sleep_until(self.guard.now().after(OUTCOME_LIMIT));
        while !condition(&self.snapshot()) {
            tokio::select! {
                result = changed.changed() => result.unwrap(),
                () = &mut guard => panic!("the Router never saw: {what}"),
            }
        }
    }

    /// While on, every page call waits for `hold_pages(false)` before it answers.
    pub fn hold_pages(&self, holding: bool) {
        self.shared.hold.send_replace(holding);
    }

    /// While on, every search call waits for `hold_searches(false)` before it answers.
    pub fn hold_searches(&self, holding: bool) {
        self.shared.hold_search.send_replace(holding);
    }

    /// Central's push as the Router's own authority receives it.
    pub fn update_fence(&self, change: impl FnOnce(&mut AuthorityFenceState)) {
        self.shared.with(|state| change(&mut state.checks.fence));
    }

    /// Saves `item` as `session_id`'s next event and sends it to every open
    /// follow of that session. Returns its event number.
    pub fn append(&self, session_id: &str, item: Item) -> u64 {
        self.shared.with(|state| {
            let session = state.sessions.get_mut(session_id).unwrap();
            assert_eq!(
                item.order.get(),
                session.newest() + 1,
                "items are appended in order"
            );
            session.items.push(item.clone());
            let session = session.clone();
            let mut gone = Vec::new();
            for follower in &mut state.follows {
                if follower.session_id == session_id {
                    let frame = event_frame(follower.next_ordinal, &session, &item);
                    follower.next_ordinal += 1;
                    if follower.sink.send(notification(&frame)).is_err() {
                        gone.push(follower.id);
                    }
                }
            }
            state
                .follows
                .retain(|follower| !gone.contains(&follower.id));
            item.order.get()
        })
    }

    /// Sends unsaved live text for the item at `item_order` to every open
    /// follow of `session_id`: its whole text first, then an addition.
    pub fn push_text(&self, session_id: &str, item_order: u64, opening: &str, addition: &str) {
        self.shared.with(|state| {
            for follower in &mut state.follows {
                if follower.session_id == session_id {
                    let open = open_text_frame(follower.next_ordinal, item_order, opening);
                    let more = text_addition_frame(
                        follower.next_ordinal + 1,
                        item_order,
                        u32::try_from(opening.len()).unwrap(),
                        addition,
                    );
                    follower.next_ordinal += 2;
                    let _ = follower.sink.send(notification(&open));
                    let _ = follower.sink.send(notification(&more));
                }
            }
        });
    }

    /// Stops the Router, dropping every connection and in-memory state, and
    /// starts it again on the same listening socket.
    ///
    /// The socket stays open across the restart, so a call dialled while the
    /// Router is down waits in the backlog and is answered by the restarted
    /// Router, never refused. Letting the socket go and binding the port again
    /// left a window in which the follow the link reopens at once was refused,
    /// the daemon ended it `continue` (Router unreachable), and that extra
    /// ending was read as the restarted Router's answer.
    pub async fn restart(&self) {
        let server = self.server.lock().unwrap().take();
        if let Some(server) = server {
            server.stop_and_wait().await;
        }
        self.shared.with(|state| {
            state.restarts += 1;
            let restarts = state.restarts;
            for session in state.sessions.values_mut() {
                session.after_restart(restarts);
            }
            state.pins.clear();
            state.follows.clear();
        });
        assert!(self.snapshot().open_follows.is_empty());
        *self.server.lock().unwrap() = Some(serve(self.listener.clone(), self.shared.clone()));
    }
}

fn serve(listener: Arc<TcpListener>, shared: Arc<Shared>) -> ServerTasks {
    let connections: Arc<Mutex<Vec<JoinHandle<()>>>> = Arc::default();
    let accept = tokio::spawn({
        let connections = connections.clone();
        async move {
            while let Ok((stream, _)) = listener.accept().await {
                let shared = shared.clone();
                let task = tokio::spawn(async move {
                    let service = service_fn(move |request| {
                        let shared = shared.clone();
                        async move { Ok::<_, Infallible>(answer(shared, request).await) }
                    });
                    let _ = http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
                let mut handles = connections.lock().unwrap();
                handles.retain(|handle| !handle.is_finished());
                handles.push(task);
            }
        }
    });
    ServerTasks {
        accept,
        connections,
    }
}
