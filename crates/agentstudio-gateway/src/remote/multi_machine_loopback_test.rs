//! Two Macs behind one gateway socket: two daemons with their own identities on loopback QUIC,
//! each with its own `GatewayHandle` and `LinkSessionSource`, routed by one
//! `MultiMachineLinkRouter`. Each daemon's Router is scripted and records what reached it.
use super::tests::{endpoint, listed_on, machine_id, scope, shared_session};
use super::*;
use crate::{session::page_service::ReadLimits, unix_http::unix_gateway_server::GatewayServer};
use agentstudio_gateway_core::remote::link_session_addresses::LinkSessionAddresses as _;
use agentstudio_link_core::{
    AuthorityFeedEpoch, AuthorityFenceState, DirectoryFeedEvent, GatewayCommand, GatewayOutput,
    PeerIdentityAlgorithm, PeerIdentityRecord,
};
use agentstudio_link_quiche::{
    CommandAnswer, CommandKey, DaemonAuthority, DaemonCommand, DaemonHandle, GatewayHandle,
    LinkClock, ManualLinkClock, MlDsa65DaemonIdentity, NegativeControls, PeerDirectory, ReadKey,
    ScriptedSource, SourceEvent, SourcePage, TokioLinkClock, WindowProfile,
    connect_gateway_introduced, start_daemon,
};
use agentstudio_link_wire::{
    CommandCall, CommandWireOutcome, EventNumber, PageEnd, PageQuery, PageRequest, RequestId,
    RouterFrame, RouterReadTool, RouterReply, SessionRef as LinkSessionRef, WorkspaceTicketBytes,
};
use aws_lc_rs::signature::{KeyPair as _, ML_DSA_65_SIGNING, PqdsaKeyPair};
use serde_json::{Value, json};
use std::{os::unix::fs::PermissionsExt, path::Path, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{mpsc, watch},
};

use workspace_capability_ticket::{
    KeyAlgorithm, KeyPurpose, KeyState, KeyValidationStatus, ML_DSA_65_SIGNATURE_BYTES,
    MachineId as TicketMachineId, OrganizationId, PersonId, TicketBody, TicketId, TicketKeyEntry,
    TicketKeyId, ValidatedTicketKeySet, WorkspaceGrant, WorkspaceId, WorkspacePermissions,
};

const START_MS: u64 = 1_796_691_000_000;
const PAGE_FIXTURES: &str = include_str!(
    "../../../agentstudio-gateway-contract/contract/router-read-contract/PageResponse.fixtures.json"
);

/// The Router's newest page of a history that starts there, split as the daemon splits it: each item, then the rest.
fn newest_page() -> SourcePage {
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

fn fixture_id(index: u64) -> uuid::Uuid {
    agentstudio_router_broker::fresh_id(START_MS + index)
}

/// Central's signer for one Mac: only this key's tickets, naming this machine, open its daemon.
struct TicketSigner {
    key: PqdsaKeyPair,
    key_id: TicketKeyId,
    organization: OrganizationId,
    person: PersonId,
    workspace: WorkspaceId,
    machine: TicketMachineId,
}

impl TicketSigner {
    fn new(machine: usize, workspace: WorkspaceId) -> Self {
        let named: uuid::Uuid = machine_id(machine).to_string().parse().unwrap();
        Self {
            key: PqdsaKeyPair::generate(&ML_DSA_65_SIGNING).unwrap(),
            key_id: TicketKeyId::from_bytes(*fixture_id(1).as_bytes()).unwrap(),
            organization: OrganizationId::from_bytes(*fixture_id(2).as_bytes()).unwrap(),
            person: PersonId::from_bytes(*fixture_id(3).as_bytes()).unwrap(),
            workspace,
            machine: TicketMachineId::from_bytes(*named.as_bytes()).unwrap(),
        }
    }

    fn authority(&self, clock: Arc<dyn LinkClock>) -> DaemonAuthority {
        let keys = ValidatedTicketKeySet::try_new(
            1,
            [TicketKeyEntry {
                kid: self.key_id,
                algorithm: KeyAlgorithm::MlDsa65,
                purpose: KeyPurpose::WorkspaceCapabilityTicket,
                state: KeyState::Active,
                public_key: self.key.public_key().as_ref().to_vec(),
                validation: KeyValidationStatus::ValidatedByUnwrapAndDerive,
            }],
        )
        .unwrap();
        let mut fence = AuthorityFenceState {
            feed_epoch: Some(AuthorityFeedEpoch::new(fixture_id(4)).unwrap()),
            organization_revision: Some(1),
            daemon_identity_generation: 1,
            ..AuthorityFenceState::default()
        };
        fence.person_revisions.insert(self.person, 1);
        fence
            .workspace_auth_epochs
            .insert((self.person, self.workspace), 1);
        fence.allowance_generations.insert(self.workspace, 1);
        DaemonAuthority::new(clock, self.machine, self.organization, keys, fence)
    }

    fn ticket(&self) -> WorkspaceTicketBytes {
        let body = TicketBody::try_new(
            self.key_id,
            TicketId::from_bytes(*fixture_id(5).as_bytes()).unwrap(),
            self.organization,
            self.person,
            self.machine,
            START_MS,
            START_MS + 300_000,
            1,
            1,
            vec![WorkspaceGrant {
                workspace_id: self.workspace,
                permissions: WorkspacePermissions::ReadWrite,
                workspace_auth_epoch: 1,
                allowance_generation: 1,
            }],
        )
        .unwrap();
        let mut signature = [0_u8; ML_DSA_65_SIGNATURE_BYTES];
        self.key
            .sign(&body.signed_message(), &mut signature)
            .unwrap();
        WorkspaceTicketBytes::new(body.encode_signed_token(&signature).into_bytes()).unwrap()
    }
}

/// One Mac's Router. A search finds nothing and says so; a command goes on record.
struct ScriptedRouter {
    workspace: WorkspaceId,
    /// The event number it puts every command on record at, its own among the Macs.
    receipt: u64,
    calls: Vec<&'static str>,
    /// While set, a page read is reported here and answered by the test.
    hold_pages: Option<mpsc::UnboundedSender<ReadKey>>,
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

#[derive(Clone, Copy, PartialEq)]
enum LinkProgress {
    Dialing,
    TicketAccepted,
    Lost,
}

/// One Mac: its daemon, its Router and this gateway's link to it.
struct LoopbackMac {
    router: Arc<Mutex<ScriptedRouter>>,
    daemon: DaemonHandle,
    gateway: GatewayHandle,
    /// How far the source has taken in the link's own outputs.
    link_progress: watch::Receiver<LinkProgress>,
    _server: agentstudio_link_quiche::DaemonServer,
}

impl LoopbackMac {
    /// Starts machine `machine`'s daemon, dials it by its own directory record and installs
    /// the link in `pool`.
    async fn link(
        machine: usize,
        pool: &MultiMachineLinkRouter,
        addresses: &ReplaceableLinkSessions,
        clock: &ManualLinkClock,
    ) -> Self {
        let workspace = WorkspaceId::from_bytes(*fixture_id(6).as_bytes()).unwrap();
        let signer = TicketSigner::new(machine, workspace);
        let identity = MlDsa65DaemonIdentity::generate_ephemeral().unwrap();
        let router = Arc::new(Mutex::new(ScriptedRouter {
            workspace,
            receipt: receipt_of(machine),
            calls: Vec::new(),
            hold_pages: None,
        }));
        let shared_clock: Arc<dyn LinkClock> = Arc::new(clock.clone());
        let daemon = DaemonHandle::new_with_authority(
            router.clone(),
            NegativeControls::none(),
            signer.authority(shared_clock.clone()),
            1,
        );
        let server = start_daemon(
            "127.0.0.1:0".parse().unwrap(),
            WindowProfile::Narrow,
            daemon.clone(),
            &identity,
            shared_clock.clone(),
        )
        .await
        .unwrap();
        let directory = PeerDirectory::new();
        directory
            .apply(DirectoryFeedEvent::Snapshot {
                cursor: 1,
                records: vec![PeerIdentityRecord {
                    algorithm: PeerIdentityAlgorithm::MlDsa65,
                    public_key: identity.raw_public_key().to_vec(),
                    generation: 1,
                    identity_key_id: fixture_id(7),
                    machine_id: uuid::Uuid::from_bytes(*signer.machine.as_bytes()),
                    organization_id: fixture_id(2),
                    address: server.local_addr,
                    not_after_unix_ms: START_MS + 3_600_000,
                }],
            })
            .unwrap();
        let (gateway, outputs) = GatewayHandle::new(shared_clock.clone(), NegativeControls::none());
        let dial = connect_gateway_introduced(
            &gateway,
            &directory,
            signer.machine,
            signer.ticket(),
            WindowProfile::Narrow,
        )
        .await
        .unwrap();
        let (progress, mut link_progress) = watch::channel(LinkProgress::Dialing);
        // The source routes each output before it asks for the next one, so the ask after an
        // output marks that output taken in.
        let outputs = futures_util::stream::unfold(
            (outputs, None, progress),
            |(mut outputs, handed, progress)| async move {
                if let Some(handed) = handed {
                    progress.send_replace(handed);
                }
                let output = outputs.recv().await?;
                let handed = match output {
                    GatewayOutput::WorkspaceTicketAccepted { .. } => {
                        Some(LinkProgress::TicketAccepted)
                    }
                    GatewayOutput::ConnectionLost { .. } => Some(LinkProgress::Lost),
                    _ => None,
                };
                Some((output, (outputs, handed, progress)))
            },
        );
        let commands = gateway.clone();
        let source = LinkSessionSource::new(
            Arc::new(move |command| commands.send(command)),
            outputs,
            Arc::new(addresses.clone()),
        )
        .with_command_driving(shared_clock, Some(dial.connection));
        pool.install_link(machine_id(machine), Arc::new(source));
        link_progress
            .wait_for(|progress| *progress == LinkProgress::TicketAccepted)
            .await
            .unwrap();
        Self {
            router,
            daemon,
            gateway,
            link_progress,
            _server: server,
        }
    }

    fn taken(&self) -> Vec<&'static str> {
        let mut calls = std::mem::take(&mut self.router.lock().unwrap().calls);
        calls.sort_unstable();
        calls
    }

    async fn cut_link(&self) {
        self.gateway.send(GatewayCommand::AbandonConnection);
        self.link_progress
            .clone()
            .wait_for(|progress| *progress == LinkProgress::Lost)
            .await
            .unwrap();
    }
}

/// One tool call on its own connection: the HTTP status and the structured answer.
async fn call(socket: &Path, tool: &str, arguments: Value) -> (u16, Value) {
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

async fn page(socket: &Path, machine: usize) -> (u16, Value) {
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

async fn prompt(socket: &Path, machine: usize) -> (u16, Value) {
    let request = json!({
        "requestId": format!("01936b2e-1a2b-7c3d-8e4f-{machine:012x}"),
        "expiresAtMs": START_MS + 60_000,
        "action": { "kind": "queuePrompt", "parts": [{ "kind": "text", "text": "go" }], "settings": {} },
    });
    let arguments = json!({ "target": shared_session(machine), "request": request });
    let (status, answer) = call(socket, "session_command_submit", arguments).await;
    (status, answer["outcome"].clone())
}

async fn focus(socket: &Path, machine: usize, number: u64) -> Value {
    let arguments = json!({ "target": shared_session(machine), "switchNumber": number });
    let (status, answer) = call(socket, "session_focus", arguments).await;
    assert_eq!(status, 200);
    answer
}

/// Runs `story` against one socket over machines 0, 1 and 2, with links to 0 and 1 only.
async fn on_two_macs<Story: Future<Output = ()>>(
    story: impl FnOnce(std::path::PathBuf, Arc<[LoopbackMac; 2]>) -> Story,
) {
    let clock = ManualLinkClock::at_unix_ms(START_MS);
    let addresses = listed_on(&[0, 1, 2]);
    assert_eq!(addresses.readable_sessions().len(), 3);
    let pool = MultiMachineLinkRouter::new(scope(), addresses.clone());
    // Shared whole: a story that captured one field of a Mac would drop the rest of it, and
    // with it the link.
    let macs = Arc::new([
        LoopbackMac::link(0, &pool, &addresses, &clock).await,
        LoopbackMac::link(1, &pool, &addresses, &clock).await,
    ]);
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = directory.path().join("gw.sock");
    let stop = CancellationToken::new();
    let server = GatewayServer::bind_on_clock(
        &socket,
        pool,
        scope(),
        ReadLimits::CANDIDATE,
        Arc::new(clock),
    )
    .await
    .unwrap()
    .with_fixture_peer();
    let serving = tokio::spawn(server.serve(stop.clone()));
    // Only bounds a wait that would otherwise hang; nothing here passes by waiting.
    let guard = TokioLinkClock::starting_now(START_MS);
    tokio::select! {
        () = story(socket, macs) => {}
        () = guard.sleep_until(guard.now().after(Duration::from_secs(20))) => panic!("the story hung"),
    }
    stop.cancel();
    serving.await.unwrap().unwrap();
}

#[tokio::test]
async fn each_call_on_one_socket_reaches_the_mac_that_owns_it_and_no_other() {
    on_two_macs(|socket, macs| async move {
        let [first, second] = &*macs;
        let (pages, searches, prompts) = tokio::join!(
            async { tokio::join!(page(&socket, 0), page(&socket, 1)) },
            async { tokio::join!(search(&socket, 0), search(&socket, 1)) },
            async { tokio::join!(prompt(&socket, 0), prompt(&socket, 1)) },
        );
        let read = (200, json!("ok"));
        assert_eq!(pages, (read.clone(), read.clone()));
        assert_eq!(searches, ((200, json!([])), (200, json!([]))));
        // Each prompt came back with the receipt of its own Mac's Router.
        let on_record = |machine| {
            let receipt = receipt_of(machine);
            (200, json!({ "kind": "onRecord", "receipt": receipt }))
        };
        assert_eq!(prompts, (on_record(0), on_record(1)));
        assert_eq!(first.taken(), ["command", "page", "search"]);
        assert_eq!(second.taken(), ["command", "page", "search"]);

        // Machine 2 is listed and has no link. Machine 3 is one no scope names.
        assert_eq!(page(&socket, 2).await, (200, json!("unavailable")));
        assert_eq!(search(&socket, 2).await, (200, json!("unavailable")));
        assert_eq!(page(&socket, 3).await.0, 403);
        assert_eq!(search(&socket, 3).await.0, 403);

        // The same session on the other Mac is asked for by its own endpoint alone.
        assert_eq!(page(&socket, 1).await, read);
        assert_eq!(first.taken(), [""; 0]);
        assert_eq!(second.taken(), ["page"]);
    })
    .await;
}

#[tokio::test]
async fn the_newest_switch_wins_across_macs_and_a_late_one_reaches_neither() {
    on_two_macs(|socket, macs| async move {
        let [first, second] = &*macs;
        let accepted = |number| json!({ "accepted": true, "currentSwitchNumber": number });
        assert_eq!(focus(&socket, 0, 1).await, accepted(1));
        assert_eq!(focus(&socket, 1, 2).await, accepted(2));

        let late = focus(&socket, 0, 2).await;

        assert_eq!(late, json!({ "accepted": false, "currentSwitchNumber": 2 }));
        // A page carries its link's own newest switch, so each daemon has applied it by now.
        assert_eq!(page(&socket, 0).await, (200, json!("ok")));
        assert_eq!(page(&socket, 1).await, (200, json!("ok")));
        assert_eq!(first.daemon.stats().applied_switch, Some(1));
        assert_eq!(second.daemon.stats().applied_switch, Some(2));
    })
    .await;
}

#[tokio::test]
async fn one_mac_going_away_leaves_the_others_waiting_read_and_next_calls_alone() {
    on_two_macs(|socket, macs| async move {
        let [first, second] = &*macs;
        let (held, mut waiting) = mpsc::unbounded_channel();
        first.router.lock().unwrap().hold_pages = Some(held);
        let reading = page(&socket, 0);
        tokio::pin!(reading);
        let read = tokio::select! {
            early = &mut reading => panic!("the held page answered: {early:?}"),
            read = waiting.recv() => read.unwrap(),
        };

        second.cut_link().await;

        assert_eq!(page(&socket, 1).await, (200, json!("unavailable")));
        assert_eq!(search(&socket, 1).await, (200, json!("unavailable")));
        first.router.lock().unwrap().hold_pages = None;
        first.daemon.send(DaemonCommand::AnswerPage {
            read,
            page: newest_page(),
        });
        assert_eq!(reading.await, (200, json!("ok")));
        assert_eq!(page(&socket, 0).await, (200, json!("ok")));
        assert_eq!(search(&socket, 0).await, (200, json!([])));
        assert_eq!(second.taken(), [""; 0]);
    })
    .await;
}
