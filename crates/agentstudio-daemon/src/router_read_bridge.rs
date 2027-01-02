//! The daemon's Router bridge (M10): one Router read for each page-kind
//! request and each follow the link admits, each its own task on the
//! runtime, never under the link's lock. An answer goes back to the link as a
//! daemon command; a cancel aborts the task, which drops its Router
//! connection, so nothing keeps reading for a stream that is gone (R9, R6).
//!
//! Every read carries the ticket the link admitted it under, so the Router
//! verifies it again (R2), and a reader id. Each new page pin has its own reader
//! until it is superseded or the link closes.
//!
//! Command calls and stage pieces (M4) are bridged the same way; their logic
//! lives in `router_command_bridge`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use agentstudio_link_quiche::daemon_source::WorkspaceBinding;
use agentstudio_link_quiche::{
    CommandAnswer, CommandKey, DaemonCommand, DaemonHandle, FollowKey, LinkSerial, ReadKey,
    ScriptedSource, SourceEvent, SourcePage,
};
use agentstudio_link_wire::{
    CommandCall, CommandPiece, EventNumber, FollowEnd, PageEnd, PageFailureReason, PageQuery,
    PageRefusalReason, PageRequest, RequestId, RouterFrame, RouterReadTool, SessionRef,
    WorkspaceTicketBytes,
};
use tokio::runtime::Handle;
use tokio::task::AbortHandle;
use workspace_capability_ticket::WorkspaceId;

use crate::router_call_shapes::{http_tool, link_answer, router_request_for};
use crate::router_follow_frames::{
    KnownPlace, SortedFrame, follow_request, follow_start, pre_target_end, sort_frame,
};
use crate::router_http_client::{
    FollowReply, FollowStreamEvent, ReaderSessionId, RouterCallError, RouterCredential,
    RouterHttpClient,
};
use crate::session_workspace_directory::SessionWorkspaceDirectory;
use router_command_bridge::CommandCalls;
use router_pin_readers::RouterPinReaders;

/// What the bridge has done, for checks: every Router read and command call
/// it started, and every one it cancelled or aborted because the link stopped
/// its stream or its connection closed.
#[derive(Debug, Default)]
pub struct BridgeCounters {
    pub page_reads_started: AtomicU64,
    pub page_reads_cancelled: AtomicU64,
    pub follows_started: AtomicU64,
    pub follows_cancelled: AtomicU64,
    pub command_calls_started: AtomicU64,
    pub command_calls_aborted: AtomicU64,
}

impl BridgeCounters {
    pub fn read(counter: &AtomicU64) -> u64 {
        counter.load(Ordering::SeqCst)
    }
}

type Places = Arc<Mutex<HashMap<(LinkSerial, SessionRef), KnownPlace>>>;

/// Where the bridge sends its answers: the daemon it serves, set once the
/// daemon exists (the daemon holds the bridge as its source).
pub type DaemonSlot = Arc<OnceLock<DaemonHandle>>;

/// The source behind the daemon link in production.
pub struct RouterReadBridge {
    pub(crate) runtime: Handle,
    pub(crate) client: RouterHttpClient,
    pub(crate) machine_id: String,
    directory: Arc<dyn SessionWorkspaceDirectory>,
    daemon: DaemonSlot,
    reads: HashMap<ReadKey, AbortHandle>,
    follows: HashMap<FollowKey, tokio::task::JoinHandle<FollowEnd>>,
    link_versions: std::collections::BTreeMap<LinkSerial, agentstudio_link_wire::WireVersion>,
    activity: router_activity::ActivityCache,
    replay_slots: Arc<tokio::sync::Semaphore>,
    clock: Arc<dyn agentstudio_link_core::LinkClock>,
    places: Places,
    pin_readers: RouterPinReaders,
    pub(crate) commands: CommandCalls,
    pub(crate) counters: Arc<BridgeCounters>,
}

impl RouterReadBridge {
    pub fn new(
        runtime: Handle,
        client: RouterHttpClient,
        machine_id: String,
        directory: Arc<dyn SessionWorkspaceDirectory>,
        daemon: DaemonSlot,
        clock: Arc<dyn agentstudio_link_core::LinkClock>,
    ) -> Self {
        client.bind_clock(clock.clone());
        Self {
            runtime,
            client,
            machine_id,
            directory,
            commands: CommandCalls::new(daemon.clone()),
            daemon,
            reads: HashMap::new(),
            follows: HashMap::new(),
            link_versions: Default::default(),
            activity: HashMap::new(),
            replay_slots: Arc::new(tokio::sync::Semaphore::new(2)),
            clock,
            places: Arc::default(),
            pin_readers: RouterPinReaders::default(),
            counters: Arc::default(),
        }
    }

    pub fn counters(&self) -> Arc<BridgeCounters> {
        self.counters.clone()
    }

    /// The link reader for calls that do not own a page pin.
    pub(crate) fn reader(link: LinkSerial) -> Option<ReaderSessionId> {
        ReaderSessionId::new(format!("agentstudio-daemon-link-{}", link.0))
    }

    fn send(daemon: &DaemonSlot, command: DaemonCommand) {
        if let Some(daemon) = daemon.get() {
            daemon.send(command);
        }
    }

    /// Lets go of finished reads' and calls' handles so the maps stay near
    /// what is open.
    pub(crate) fn forget_finished(&mut self) {
        self.reads.retain(|_, task| !task.is_finished());
        self.follows.retain(|_, task| !task.is_finished());
        self.commands.forget_finished();
    }

    fn start_read(
        &mut self,
        read: ReadKey,
        request: &PageRequest,
        ticket: Option<&WorkspaceTicketBytes>,
    ) -> SourcePage {
        let PageQuery::RouterCall { tool, arguments } = &request.query else {
            return refused(PageRefusalReason::BadRequest);
        };
        if *tool == RouterReadTool::StartOptions {
            return refused(PageRefusalReason::BadRequest);
        }
        if *tool == RouterReadTool::WaitingApprovals
            && arguments.as_bytes() == br#"{"activity":true}"#
        {
            return self.start_activity(read, request.session.clone(), ticket);
        }
        self.start_router_read(read, *tool, arguments, Some(&request.session), ticket)
    }
    fn start_router_read(
        &mut self,
        read: ReadKey,
        tool: RouterReadTool,
        arguments: &agentstudio_link_wire::RouterCallArguments,
        session: Option<&SessionRef>,
        ticket: Option<&WorkspaceTicketBytes>,
    ) -> SourcePage {
        let Ok(mut body) = router_request_for(tool, arguments, &self.machine_id, session) else {
            return refused(PageRefusalReason::BadRequest);
        };
        self.apply_version(read.link, &mut body);
        let (Some(credential), Some(reader)) = (
            ticket.and_then(|ticket| RouterCredential::from_ticket_bytes(ticket.as_bytes())),
            Self::reader(read.link),
        ) else {
            return refused(PageRefusalReason::NotAdmitted);
        };
        self.forget_finished();
        self.counters
            .page_reads_started
            .fetch_add(1, Ordering::SeqCst);
        let client = self.client.clone();
        let daemon = self.daemon.clone();
        let places = self.places.clone();
        // Only a newest page is a new baseline whose history a follow starts
        // after; an older or around page read while following keeps the
        // follow's own place.
        let baseline = tool == RouterReadTool::Page && asks_newest(arguments.as_bytes());
        let mut pending = None;
        let reader = if tool == RouterReadTool::Page {
            match body
                .pointer("/selector/kind")
                .and_then(serde_json::Value::as_str)
            {
                Some("newest" | "around") => {
                    let Some(pin) =
                        self.pin_readers
                            .begin(read.link, &client, &self.runtime, &credential)
                    else {
                        return refused(PageRefusalReason::NotAdmitted);
                    };
                    let id = pin.reader().clone();
                    pending = Some(pin);
                    id
                }
                Some("olderThan") => body
                    .pointer("/selector/pinId")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|pin| self.pin_readers.lookup(read.link, session?, pin))
                    .unwrap_or(reader),
                _ => reader,
            }
        } else {
            reader
        };
        let session = session.cloned();
        let task = self.runtime.spawn(async move {
            let answered = client
                .call(http_tool(tool), &body, &credential, &reader)
                .await;
            let page = match answered {
                Ok(reply) => {
                    if baseline && let Some(session) = &session {
                        remember_page_history(&places, read.link, session, reply.as_str());
                    }
                    if matches!(
                        tool,
                        RouterReadTool::Capabilities
                            | RouterReadTool::StartOptions
                            | RouterReadTool::AccountOptions
                            | RouterReadTool::FilesFind
                    ) {
                        match agentstudio_link_wire::RouterReply::new(
                            reply.as_str().as_bytes().to_vec(),
                        ) {
                            Some(reply) => SourcePage::ending(PageEnd::Answered {
                                item_count: 0,
                                reply: Box::new(reply),
                            }),
                            None => failed(PageFailureReason::BadFrame),
                        }
                    } else {
                        link_answer(reply.as_str())
                    }
                }
                Err(RouterCallError::Unreachable(_) | RouterCallError::HttpStatus(_)) => {
                    failed(PageFailureReason::RouterUnreachable)
                }
                Err(RouterCallError::MalformedReply(_) | RouterCallError::StreamBroken(_)) => {
                    failed(PageFailureReason::BadFrame)
                }
            };
            if let (Some(pin), Some(session), PageEnd::Answered { reply, .. }) =
                (pending, session, &page.end)
            {
                pin.register(session, reply.as_bytes());
            }
            Self::send(&daemon, DaemonCommand::AnswerPage { read, page });
        });
        self.reads.insert(read, task.abort_handle());
        SourcePage::answered_later()
    }

    fn start_follow(
        &mut self,
        follow: &FollowKey,
        after: EventNumber,
        ticket: Option<&WorkspaceTicketBytes>,
        admitted: Option<WorkspaceId>,
    ) {
        let known = lock(&self.places)
            .get(&(follow.link, follow.session.clone()))
            .cloned();
        let credential =
            ticket.and_then(|ticket| RouterCredential::from_ticket_bytes(ticket.as_bytes()));
        let (Some(start), Some(credential), Some(reader)) = (
            follow_start(known.as_ref(), after),
            credential,
            Self::reader(follow.link),
        ) else {
            // No place to start from that the Router could honour: start again.
            Self::send(
                &self.daemon,
                DaemonCommand::EndFollowOn {
                    follow: follow.clone(),
                    end: FollowEnd::StartAgain,
                },
            );
            return;
        };
        self.forget_finished();
        self.counters.follows_started.fetch_add(1, Ordering::SeqCst);
        let mut body = follow_request(&self.machine_id, &follow.session, start);
        self.apply_version(follow.link, &mut body);
        let client = self.client.clone();
        let daemon = self.daemon.clone();
        let places = self.places.clone();
        let key = follow.clone();
        let directory = self.directory.clone();
        let updates = directory.subscribe_changes();
        // Only clearing the table advances the epoch. Watch may coalesce a
        // disconnect and the entire next snapshot before this task runs.
        let epoch = updates.as_ref().map(|rx| *rx.borrow());
        let task = self.runtime.spawn(async move {
            let revoked = async {
                let Some(mut updates) = updates else {
                    return std::future::pending::<FollowEnd>().await;
                };
                loop {
                    let replaced = Some(*updates.borrow_and_update()) != epoch;
                    match directory.follow_binding(&key.session) {
                        WorkspaceBinding::Unavailable => return FollowEnd::Stop,
                        WorkspaceBinding::Ready(current) if admitted.is_none() || current != admitted => return FollowEnd::NotAdmitted,
                        WorkspaceBinding::Ready(_) => {}
                    }
                    if replaced || updates.changed().await.is_err() {
                        return FollowEnd::Stop;
                    }
                }
            };
            let end = tokio::select! {biased;
                end=revoked=>{
                    if end == FollowEnd::NotAdmitted {
                        Self::send(&daemon, DaemonCommand::BindingRevokedOn { follow: key.clone() });
                        return end;
                    }
                    end
                },
                end=relay_follow(&client,&body,&credential,&reader,&key,&daemon,&places)=>end
            };
            Self::send(&daemon, DaemonCommand::EndFollowOn { follow: key, end });
            end
        });
        if let Some(previous) = self.follows.insert(follow.clone(), task) {
            previous.abort();
        }
    }
}

/// Relays one Router follow to the link until it ends; returns its ending.
async fn relay_follow(
    client: &RouterHttpClient,
    body: &serde_json::Value,
    credential: &RouterCredential,
    reader: &ReaderSessionId,
    follow: &FollowKey,
    daemon: &DaemonSlot,
    places: &Places,
) -> FollowEnd {
    let mut stream = match client.follow(body, credential, reader).await {
        Ok(FollowReply::Stream(stream)) => stream,
        Ok(FollowReply::Ended(reply)) => return pre_target_end(reply.as_str()),
        // The Router could not be reached or answered with an error: the
        // follow continues from its witnessed place when the gateway asks.
        Err(_) => return FollowEnd::Continue,
    };
    loop {
        let raw = match stream.next_event().await {
            Ok(Some(FollowStreamEvent::Frame(raw))) => raw,
            Ok(Some(FollowStreamEvent::End(reply))) => {
                return match sort_frame(reply.as_str()) {
                    Some(SortedFrame::End(end)) => end,
                    _ => pre_target_end(reply.as_str()),
                };
            }
            // The Router went away mid-follow (a restart): continue.
            Ok(None) | Err(_) => return FollowEnd::Continue,
        };
        let Ok(frame) = RouterFrame::new(raw.get().as_bytes().to_vec()) else {
            // A frame over the frame limit is never cut or split (R5).
            return FollowEnd::Stop;
        };
        let command = match sort_frame(raw.get()) {
            Some(SortedFrame::Saved { event, place }) => {
                lock(places).insert((follow.link, follow.session.clone()), place);
                DaemonCommand::LiveOn {
                    follow: follow.clone(),
                    event: SourceEvent { event, frame },
                }
            }
            Some(SortedFrame::Piece) => DaemonCommand::PieceOn {
                follow: follow.clone(),
                frame,
            },
            Some(SortedFrame::End(end)) => return end,
            None => return FollowEnd::Stop,
        };
        RouterReadBridge::send(daemon, command);
    }
}

/// True when a page call's arguments ask for the newest page.
fn asks_newest(arguments: &[u8]) -> bool {
    #[derive(serde::Deserialize)]
    struct Selector {
        kind: String,
    }
    #[derive(serde::Deserialize)]
    struct Arguments {
        selector: Selector,
    }
    serde_json::from_slice::<Arguments>(arguments)
        .is_ok_and(|arguments| arguments.selector.kind == "newest")
}

/// Remembers the history a newest page was read in, so a follow after that
/// page names it.
fn remember_page_history(places: &Places, link: LinkSerial, session: &SessionRef, reply: &str) {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Body {
        history_id: String,
    }
    #[derive(serde::Deserialize)]
    struct Reply {
        body: Option<Body>,
    }
    if let Ok(Reply { body: Some(body) }) = serde_json::from_str::<Reply>(reply) {
        lock(places).insert(
            (link, session.clone()),
            KnownPlace::PageHistory {
                history_id: body.history_id,
            },
        );
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn refused(reason: PageRefusalReason) -> SourcePage {
    SourcePage::ending(PageEnd::Refused { reason })
}

fn failed(reason: PageFailureReason) -> SourcePage {
    SourcePage::ending(PageEnd::Failed { reason })
}

impl RouterReadBridge {
    fn apply_version(&self, link: LinkSerial, body: &mut serde_json::Value) {
        if let Some(negotiated) = self.link_versions.get(&link)
            && let Some(version) = body.get_mut("readVersion")
        {
            *version = negotiated.0.into();
        }
    }
}
impl ScriptedSource for RouterReadBridge {
    fn start_options_on(
        &mut self,
        read: ReadKey,
        arguments: &agentstudio_link_wire::RouterCallArguments,
        ticket: Option<&WorkspaceTicketBytes>,
    ) -> SourcePage {
        self.start_router_read(read, RouterReadTool::StartOptions, arguments, None, ticket)
    }
    fn link_version(&mut self, link: LinkSerial, version: agentstudio_link_wire::WireVersion) {
        self.link_versions.insert(link, version);
    }
    fn read_page(&mut self, _request: &PageRequest) -> SourcePage {
        // Only admitted router calls are read; see `read_page_on`.
        refused(PageRefusalReason::BadRequest)
    }

    fn cancel_read(&mut self, _request: RequestId) {}

    fn follow_from(&mut self, _session: &SessionRef, _after: EventNumber) -> Vec<SourceEvent> {
        Vec::new()
    }

    fn follow_binding(&self, session: &SessionRef) -> WorkspaceBinding {
        self.directory.follow_binding(session)
    }

    fn session_workspace(&self, session: &SessionRef) -> Option<WorkspaceId> {
        self.directory.workspace_of(session)
    }

    fn read_page_on(
        &mut self,
        read: ReadKey,
        request: &PageRequest,
        ticket: Option<&WorkspaceTicketBytes>,
    ) -> SourcePage {
        self.start_read(read, request, ticket)
    }

    fn cancel_read_on(&mut self, read: ReadKey) {
        if let Some(task) = self.reads.remove(&read) {
            if !task.is_finished() {
                self.counters
                    .page_reads_cancelled
                    .fetch_add(1, Ordering::SeqCst);
            }
            task.abort();
        }
    }

    fn follow_from_on(
        &mut self,
        follow: &FollowKey,
        after: EventNumber,
        ticket: Option<&WorkspaceTicketBytes>,
    ) -> Vec<SourceEvent> {
        self.start_follow(
            follow,
            after,
            ticket,
            self.directory.workspace_of(&follow.session),
        );
        Vec::new()
    }

    fn follow_in_workspace(
        &mut self,
        follow: &FollowKey,
        after: EventNumber,
        ticket: Option<&WorkspaceTicketBytes>,
        admitted: Option<WorkspaceId>,
    ) -> Vec<SourceEvent> {
        self.start_follow(follow, after, ticket, admitted);
        Vec::new()
    }

    fn cancel_follow_on(&mut self, follow: &FollowKey) {
        if let Some(task) = self.follows.remove(follow) {
            if !task.is_finished() {
                self.counters
                    .follows_cancelled
                    .fetch_add(1, Ordering::SeqCst);
            }
            task.abort();
        }
    }

    /// A closed connection's follow places go with it: a new connection
    /// starts from a new baseline, and the map stays near what is open. Its
    /// command calls still in flight are aborted, never resent, and its
    /// stages' cursors go.
    fn connection_closed_on(&mut self, link: LinkSerial) {
        self.activity.retain(|(owner, _), _| *owner != link);
        for (key, task) in &self.reads {
            if key.link == link {
                task.abort();
            }
        }
        self.link_versions.remove(&link);
        lock(&self.places).retain(|(place_link, _), _| *place_link != link);
        self.pin_readers.close_link(link);
        self.close_commands_on(link);
        self.forget_finished();
    }

    fn call_command_on(
        &mut self,
        command: CommandKey,
        call: &CommandCall,
        ticket: Option<&WorkspaceTicketBytes>,
    ) -> CommandAnswer {
        self.start_command(command, call, ticket)
    }

    fn append_stage_piece_on(
        &mut self,
        command: CommandKey,
        piece: &CommandPiece,
        ticket: Option<&WorkspaceTicketBytes>,
    ) -> CommandAnswer {
        self.start_piece(command, piece, ticket)
    }
}

#[path = "router_activity.rs"]
mod router_activity;

#[path = "router_pin_readers.rs"]
mod router_pin_readers;

#[path = "router_command_bridge.rs"]
mod router_command_bridge;

#[cfg(test)]
#[path = "router_read_bridge_test.rs"]
mod tests;
