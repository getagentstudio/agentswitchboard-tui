//! Two Macs for `multi_machine_loopback_test`: each a daemon with its own identity on loopback
//! QUIC, a scripted Router that records what reached it, and Central's ticket desk for it. One
//! `MultiMachineLinkPool` links them behind one gateway socket.
use super::loopback_ticket_desk::{START_MS, TicketDesk, TicketSigner, fixture_id};
use super::tests::{endpoint, listed_on, machine_id, scope, shared_session};
use super::*;
use crate::remote::{
    multi_machine_link_pool::MultiMachineLinkPool, person_link_ticket_refresh::TicketScope,
};
use crate::{session::page_service::ReadLimits, unix_http::unix_gateway_server::GatewayServer};
use agentstudio_gateway_core::ports::diagnostic_sink::{DiagnosticSink, GatewayDiagnostic};
use agentstudio_gateway_core::remote::link_session_addresses::LinkSessionAddresses as _;
use agentstudio_link_core::{DirectoryFeedEvent, PeerIdentityAlgorithm, PeerIdentityRecord};
use agentstudio_link_quiche::{
    CommandAnswer, CommandKey, DaemonHandle, DaemonServer, LinkClock, ManualLinkClock,
    MlDsa65DaemonIdentity, NegativeControls, PeerDirectory, ReadKey, ScriptedSource, SourceEvent,
    SourcePage, TokioLinkClock, WindowProfile, start_daemon,
};
use agentstudio_link_wire::{
    CommandCall, CommandWireOutcome, EventNumber, PageEnd, PageQuery, PageRequest, RequestId,
    RouterFrame, RouterReadTool, RouterReply, SessionRef as LinkSessionRef, WorkspaceTicketBytes,
};
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::mpsc,
};
use workspace_capability_ticket::WorkspaceId;

const PAGE_FIXTURES: &str = include_str!(
    "../../../agentstudio-gateway-contract/contract/router-read-contract/PageResponse.fixtures.json"
);

/// The Router's newest page of a history that starts there, split as the daemon splits it: each item, then the rest.
pub(super) fn newest_page() -> SourcePage {
    let mut examples: Value = serde_json::from_str(PAGE_FIXTURES).unwrap();
    let mut reply = examples["examples"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|example| example["name"] == "newest-page")
        .unwrap()["value"]
        .take();
    let items: Vec<_> = reply["body"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| RouterFrame::new(serde_json::to_vec(item).unwrap()).unwrap())
        .collect();
    reply["body"].as_object_mut().unwrap().remove("items");
    reply["body"]["older"] = json!({ "kind": "exhausted" });
    answered(items, &reply)
}

fn answered(items: Vec<RouterFrame>, reply: &Value) -> SourcePage {
    SourcePage {
        end: PageEnd::Answered {
            item_count: u32::try_from(items.len()).unwrap(),
            reply: Box::new(router_reply(reply)),
        },
        items,
        raw_bytes_follow: false,
    }
}

fn router_reply(reply: &Value) -> RouterReply {
    RouterReply::new(serde_json::to_vec(reply).unwrap()).unwrap()
}

/// One Mac's Router. A search finds nothing and says so; a command goes on record.
pub(super) struct ScriptedRouter {
    workspace: WorkspaceId,
    /// The event number it puts every command on record at, its own among the Macs.
    receipt: u64,
    calls: Vec<&'static str>,
    /// While set, a page read is reported here and answered by the test.
    pub(super) hold_pages: Option<mpsc::UnboundedSender<ReadKey>>,
}

impl ScriptedSource for ScriptedRouter {
    fn read_page(&mut self, request: &PageRequest) -> SourcePage {
        match &request.query {
            PageQuery::RouterCall {
                tool: RouterReadTool::Search,
                ..
            } => {
                self.calls.push("search");
                let body = json!({
                    "resultId": "01890f2e-7b4c-7cc0-98c4-000000000007",
                    "hits": [], "next": { "kind": "exhausted" }, "truncated": false,
                });
                answered(Vec::new(), &json!({ "kind": "ok", "body": body }))
            }
            _ => {
                self.calls.push("page");
                newest_page()
            }
        }
    }
    fn session_workspace(&self, _: &LinkSessionRef) -> Option<WorkspaceId> {
        Some(self.workspace)
    }
    fn read_page_on(
        &mut self,
        read: ReadKey,
        request: &PageRequest,
        _: Option<&WorkspaceTicketBytes>,
    ) -> SourcePage {
        if let Some(held) = &self.hold_pages {
            held.send(read).unwrap();
            return SourcePage::answered_later();
        }
        self.read_page(request)
    }
    fn cancel_read(&mut self, _: RequestId) {}
    fn follow_from(&mut self, _: &LinkSessionRef, _: EventNumber) -> Vec<SourceEvent> {
        Vec::new()
    }
    fn call_command_on(
        &mut self,
        _: CommandKey,
        _: &CommandCall,
        _: Option<&WorkspaceTicketBytes>,
    ) -> CommandAnswer {
        self.calls.push("command");
        let reply = json!({ "kind": "answered", "ending": { "kind": "received", "eventNumber": self.receipt } });
        CommandAnswer::Now(CommandWireOutcome::Answered(router_reply(&reply)))
    }
}

/// The receipt only machine `machine`'s Router gives.
fn receipt_of(machine: usize) -> u64 {
    [42, 43][machine]
}

/// One Mac: its daemon, its Router and Central's desk for its tickets.
pub(super) struct LoopbackMac {
    pub(super) router: Arc<Mutex<ScriptedRouter>>,
    pub(super) daemon: DaemonHandle,
    pub(super) authority: agentstudio_link_quiche::DaemonAuthority,
    pub(super) desk: TicketDesk,
    machine: usize,
    identity: MlDsa65DaemonIdentity,
    address: SocketAddr,
    server: Option<DaemonServer>,
}

impl LoopbackMac {
    async fn start(machine: usize, lifetime_ms: u64, clock: &ManualLinkClock) -> Self {
        let workspace = WorkspaceId::from_bytes(*fixture_id(6).as_bytes()).unwrap();
        let signer = Arc::new(TicketSigner::new(machine, workspace));
        let router = Arc::new(Mutex::new(ScriptedRouter {
            workspace,
            receipt: receipt_of(machine),
            calls: Vec::new(),
            hold_pages: None,
        }));
        let authority = signer.authority(Arc::new(clock.clone()));
        let mut mac = Self {
            daemon: Self::daemon_over(&router, authority.clone()),
            authority,
            router,
            desk: TicketDesk {
                signer,
                lifetime_ms,
                clock: clock.clone(),
                issued_at_ms: Arc::default(),
                closed: Arc::default(),
            },
            machine,
            identity: MlDsa65DaemonIdentity::generate_ephemeral().unwrap(),
            address: "127.0.0.1:0".parse().unwrap(),
            server: None,
        };
        mac.listen().await;
        mac
    }

    fn daemon_over(
        router: &Arc<Mutex<ScriptedRouter>>,
        authority: agentstudio_link_quiche::DaemonAuthority,
    ) -> DaemonHandle {
        DaemonHandle::new_with_authority(router.clone(), NegativeControls::none(), authority, 1)
    }

    async fn listen(&mut self) {
        let server = start_daemon(
            self.address,
            WindowProfile::Narrow,
            self.daemon.clone(),
            &self.identity,
            Arc::new(self.desk.clock.clone()),
        )
        .await
        .unwrap();
        self.address = server.local_addr;
        self.server = Some(server);
    }

    /// The daemon closes its links and frees its address.
    pub(super) async fn stop_daemon(&mut self) {
        self.server.take().unwrap().shutdown().await;
    }

    /// A new daemon process at the same address, with the same identity.
    pub(super) async fn restart_daemon(&mut self) {
        self.authority = self
            .desk
            .signer
            .authority(Arc::new(self.desk.clock.clone()));
        self.daemon = Self::daemon_over(&self.router, self.authority.clone());
        self.listen().await;
    }

    fn record(&self) -> PeerIdentityRecord {
        PeerIdentityRecord {
            algorithm: PeerIdentityAlgorithm::MlDsa65,
            public_key: self.identity.raw_public_key().to_vec(),
            generation: 1,
            identity_key_id: fixture_id(7),
            machine_id: uuid::Uuid::from_bytes(*self.desk.signer.machine.as_bytes()),
            organization_id: fixture_id(2),
            address: self.address,
            not_after_unix_ms: START_MS + 3_600_000,
        }
    }

    pub(super) fn tickets(&self) -> TicketScope {
        TicketScope {
            machine_id: machine_id(self.machine),
            workspace_ids: None,
        }
    }

    /// The calls its Router took since last asked.
    pub(super) fn taken(&self) -> Vec<&'static str> {
        let mut calls = std::mem::take(&mut self.router.lock().unwrap().calls);
        calls.sort_unstable();
        calls
    }
}

struct ToldEvents(mpsc::UnboundedSender<GatewayDiagnostic>);

impl DiagnosticSink for ToldEvents {
    fn emit(&self, event: GatewayDiagnostic) {
        let _ = self.0.send(event);
    }
}

/// One gateway socket over machines 0, 1 and 2, with links to 0 and 1 only.
pub(super) struct TwoMacs {
    pub(super) socket: PathBuf,
    pub(super) macs: [LoopbackMac; 2],
    pub(super) pool: MultiMachineLinkPool,
    pub(super) clock: ManualLinkClock,
    pub(super) told: mpsc::UnboundedReceiver<GatewayDiagnostic>,
    tell: Arc<ToldEvents>,
    peers: PeerDirectory,
    prompts: AtomicU64,
}

impl TwoMacs {
    pub(super) async fn page(&self, machine: usize) -> (u16, Value) {
        page(&self.socket, machine).await
    }

    pub(super) async fn search(&self, machine: usize) -> (u16, Value) {
        search(&self.socket, machine).await
    }

    /// A new prompt each time, on record at its own Mac's Router if it got there.
    pub(super) async fn prompt(&self, machine: usize) -> (u16, Value) {
        let serial = self.prompts.fetch_add(1, Ordering::Relaxed);
        prompt(&self.socket, machine, serial).await
    }

    /// Machine `machine` answers a read, a search and a prompt, each with its own Router's answer.
    pub(super) async fn assert_serves(&self, machine: usize) {
        assert_eq!(self.page(machine).await, (200, json!("ok")));
        assert_eq!(self.search(machine).await, (200, json!([])));
        assert_eq!(self.prompt(machine).await, on_record(machine));
        assert_eq!(self.macs[machine].taken(), ["command", "page", "search"]);
    }

    /// Reads, searches and prompts of `machine` all fail at once, and its Router sees none.
    pub(super) async fn assert_away(&self, machine: usize) {
        let away = (200, json!("unavailable"));
        assert_eq!(self.page(machine).await, away);
        assert_eq!(self.search(machine).await, away);
        assert_eq!(self.prompt(machine).await, away);
        assert_eq!(self.macs[machine].taken(), [""; 0]);
    }

    /// Reads `machine` until `holds`. Each read is a round trip to its daemon, so what the
    /// link was already doing gets done, and nothing but those reads may reach its Router.
    pub(super) async fn read_until(&self, machine: usize, holds: impl Fn(&(u16, Value)) -> bool) {
        while !holds(&self.page(machine).await) {}
        let taken = self.macs[machine].taken();
        assert!(taken.iter().all(|call| *call == "page"), "{taken:?}");
    }

    /// Another pool behind the same router and socket, with no links yet.
    pub(super) fn successor_pool(&self) -> MultiMachineLinkPool {
        MultiMachineLinkPool::new(
            self.pool.router().clone(),
            self.peers.clone(),
            Arc::new(self.clock.clone()),
            self.tell.clone(),
        )
    }
}

pub(super) fn on_record(machine: usize) -> (u16, Value) {
    let receipt = receipt_of(machine);
    (200, json!({ "kind": "onRecord", "receipt": receipt }))
}

/// One tool call on its own connection: the HTTP status and the structured answer.
pub(super) async fn call(socket: &Path, tool: &str, arguments: Value) -> (u16, Value) {
    let body = json!({
        "jsonrpc": "2.0", "id": tool, "method": "tools/call",
        "params": { "name": tool, "arguments": arguments }
    })
    .to_string();
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: gateway\r\nAgentStudio-Wire-Version: 1\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut peer = tokio::net::UnixStream::connect(socket).await.unwrap();
    peer.write_all(request.as_bytes()).await.unwrap();
    let mut raw = String::new();
    peer.read_to_string(&mut raw).await.unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    let body: Value = serde_json::from_str(body).unwrap_or_default();
    (status, body["result"]["structuredContent"].clone())
}

pub(super) async fn page(socket: &Path, machine: usize) -> (u16, Value) {
    let arguments = json!({
        "target": shared_session(machine), "selector": { "kind": "newest" },
        "messageLimit": 20, "maxBytes": 512 * 1024,
    });
    let (status, answer) = call(socket, "session_read_page", arguments).await;
    (status, answer["kind"].clone())
}

async fn search(socket: &Path, machine: usize) -> (u16, Value) {
    let arguments = json!({ "scope": { "kind": "workspace", "endpoint": endpoint(machine) }, "words": "parser", "limit": 5 });
    let (status, answer) = call(socket, "session_search", arguments).await;
    let hits = &answer["hits"];
    let shown = if hits.is_null() {
        &answer["kind"]
    } else {
        hits
    };
    (status, shown.clone())
}

async fn prompt(socket: &Path, machine: usize, serial: u64) -> (u16, Value) {
    let request = json!({
        "requestId": format!("01936b2e-1a2b-7c3d-8e4f-{serial:012x}"),
        "expiresAtMs": START_MS + 600_000,
        "action": { "kind": "queuePrompt", "parts": [{ "kind": "text", "text": "go" }], "settings": {} },
    });
    let arguments = json!({ "target": shared_session(machine), "request": request });
    let (status, answer) = call(socket, "session_command_submit", arguments).await;
    let outcome = &answer["outcome"];
    let shown = if outcome.is_null() {
        &answer["kind"]
    } else {
        outcome
    };
    (status, shown.clone())
}

pub(super) async fn focus(socket: &Path, machine: usize, number: u64) -> Value {
    let arguments = json!({ "target": shared_session(machine), "switchNumber": number });
    let (status, answer) = call(socket, "session_focus", arguments).await;
    assert_eq!(status, 200);
    answer
}

/// Runs `story` over two linked Macs whose tickets last `lifetimes`.
pub(super) async fn on_two_macs(lifetimes: [Duration; 2], story: impl AsyncFnOnce(TwoMacs)) {
    let clock = ManualLinkClock::at_unix_ms(START_MS);
    let shared_clock: Arc<dyn LinkClock> = Arc::new(clock.clone());
    let addresses = listed_on(&[0, 1, 2]);
    assert_eq!(addresses.readable_sessions().len(), 3);
    let [first, second] = lifetimes.map(|lifetime| u64::try_from(lifetime.as_millis()).unwrap());
    let macs = [
        LoopbackMac::start(0, first, &clock).await,
        LoopbackMac::start(1, second, &clock).await,
    ];
    let peers = PeerDirectory::new();
    peers
        .apply(DirectoryFeedEvent::Snapshot {
            cursor: 1,
            records: macs.iter().map(LoopbackMac::record).collect(),
        })
        .unwrap();
    let (tell, told) = mpsc::unbounded_channel();
    let tell = Arc::new(ToldEvents(tell));
    let pool = MultiMachineLinkPool::new(
        MultiMachineLinkRouter::new(scope(), addresses),
        peers.clone(),
        shared_clock.clone(),
        tell.clone(),
    );
    for mac in &macs {
        pool.connect_machine(mac.desk.person_link(), mac.tickets())
            .await
            .unwrap();
    }
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = directory.path().join("gw.sock");
    let stop = CancellationToken::new();
    let server = GatewayServer::bind_on_clock(
        &socket,
        pool.router().clone(),
        scope(),
        ReadLimits::CANDIDATE,
        shared_clock,
    )
    .await
    .unwrap()
    .with_fixture_peer();
    let serving = tokio::spawn(server.serve(stop.clone()));
    let scene = TwoMacs {
        socket,
        macs,
        pool,
        clock,
        told,
        tell,
        peers,
        prompts: AtomicU64::new(0),
    };
    // Only bounds a wait that would otherwise hang; nothing here passes by waiting.
    let guard = TokioLinkClock::starting_now(START_MS);
    tokio::select! {
        () = story(scene) => {}
        () = guard.sleep_until(guard.now().after(Duration::from_secs(20))) => panic!("the story hung"),
    }
    stop.cancel();
    serving.await.unwrap().unwrap();
}
