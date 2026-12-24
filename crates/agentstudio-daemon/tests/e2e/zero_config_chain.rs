//! A Mac with no config files: `agentstudio-daemon --auto` and `agentstudio-gateway --auto`
//! each ask the Router's broker who the Mac is enrolled as, find each other through it, and
//! answer a screen's list, page, search and prompt.
//!
//! Both run in this process on the fixture's same-user authenticator: the compiled binaries
//! trust only a signed Router, which this repository does not build. The broker, Central's
//! Person-Link and the Router's session socket are fixtures on private Unix sockets and
//! loopback.
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use agentstudio_daemon::broker_peer_registration::DaemonPeerRegistrationClient;
use agentstudio_daemon::daemon_auto_launch::{DaemonLaunchSource, parse_daemon_arguments};
use agentstudio_daemon::daemon_bridge_server::{DaemonBridgeServer, RegisteredDaemonConfig};
use agentstudio_gateway::desktop_diagnostics::{DiagnosticSink, GatewayDiagnostic};
use agentstudio_gateway::desktop_lifecycle::{LifecycleEvent, LifecycleSignal};
use agentstudio_gateway::gateway_auto_launch::{parse_auto_arguments, run_auto_launch};
use agentstudio_link_quiche::{
    DaemonAuthority, LinkClock, MlDsa65DaemonIdentity, NegativeControls, TokioLinkClock,
    UNREAD_UNIX_ORIGIN_MS, WindowProfile,
};
use agentstudio_router_broker::broker_wire::{
    Binding, BrokerOpeningRequest, LocalEnrollmentReply, read_control, write_control,
};
use agentstudio_router_broker::fixture_broker::{
    FixtureBroker, FixtureClock, FixtureConfig, FixtureEnrollment,
};
use agentstudio_router_broker::fresh_id;
use agentstudio_router_broker::peer_transport::{BrokerEndpoint, FixtureUidAuthenticator};
use serde_json::{Value, json};
use tokio::net::{TcpStream, UnixListener, UnixStream};
use tokio::sync::mpsc;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::central_authority_snapshot::{published_floors, published_keys};
use crate::central_link_fixture::{CentralLinkFixture, PERSON_BEARER};
use crate::central_ticket_fixture::{Central, UTC_START_MS};
use crate::cli_process_scene::uuid_of;
use crate::fake_router_sessions::FakeSession;
use crate::fake_session_router::{FakeSessionRouter, RouterFaults};
use crate::fixture_isolation::isolated_path;
use crate::gateway_socket_client::tool_call;
use crate::live_link_scene::{FORTY, IN_MEMORY, OUTCOME_LIMIT, sessions};

const SERVICE: &str = "01900000-0000-7000-8000-000000000050";
const ENDPOINT: &str = "claude-local";

/// Reloads and stops as the test sends them.
struct TestSignals(mpsc::UnboundedReceiver<LifecycleEvent>);

impl LifecycleSignal for TestSignals {
    async fn next(&mut self) -> LifecycleEvent {
        self.0.recv().await.unwrap_or(LifecycleEvent::Stop)
    }
}

/// Hands the story each event the gateway tells.
struct ToldEvents(mpsc::UnboundedSender<GatewayDiagnostic>);

impl DiagnosticSink for ToldEvents {
    fn emit(&self, event: GatewayDiagnostic) {
        // The story may be over while the gateway stops.
        let _ = self.0.send(event);
    }
}

/// The two ends a story drives a running gateway by.
struct GatewayControls {
    signals: mpsc::UnboundedSender<LifecycleEvent>,
    told: mpsc::UnboundedReceiver<GatewayDiagnostic>,
}

impl GatewayControls {
    fn send(&self, event: LifecycleEvent) {
        self.signals.send(event).unwrap();
    }

    /// Why the next refused reload was refused. Events of other kinds are passed over.
    async fn next_reload_refusal(&mut self) -> String {
        loop {
            if let GatewayDiagnostic::ReloadRefused(reason) = self.told.recv().await.unwrap() {
                return reason;
            }
        }
    }
}

/// One Mac's Router home and what stands behind it.
struct EnrolledMac {
    root: PathBuf,
    central: Arc<Central>,
    feeds: CentralLinkFixture,
    router: FakeSessionRouter,
    clock: Arc<dyn LinkClock>,
    guard: TokioLinkClock,
    _home: tempfile::TempDir,
    _serving: tokio::task::JoinSet<()>,
}

fn private_socket(path: &Path) -> UnixListener {
    let listener = UnixListener::bind(path).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    listener
}

fn bindings(sessions: &[FakeSession]) -> Vec<Binding> {
    let bound = sessions.iter().filter_map(|session| {
        Some(Binding {
            service_id: SERVICE.to_owned(),
            endpoint_id: ENDPOINT.to_owned(),
            session_id: session.session_id.clone(),
            attachment_generation: 1,
            workspace_id: Some(uuid_of(*session.workspace?.as_bytes())),
        })
    });
    bound.collect()
}

impl EnrolledMac {
    async fn start() -> Self {
        // A short path: macOS keeps a socket's path within 104 bytes.
        let home = tempfile::Builder::new()
            .prefix("zc")
            .tempdir_in("/tmp")
            .unwrap();
        let root = home.path().canonicalize().unwrap();
        isolated_path(&root);
        let broker_directory = root.join("broker");
        std::fs::create_dir(&broker_directory).unwrap();
        for directory in [&root, &broker_directory] {
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let central = Arc::new(Central::new());
        let guard = TokioLinkClock::starting_now(UNREAD_UNIX_ORIGIN_MS);
        let clock: Arc<dyn LinkClock> = Arc::new(TokioLinkClock::starting_now(UTC_START_MS));
        let feeds = CentralLinkFixture::start(central.clone(), sessions(), false).await;
        let router = FakeSessionRouter::start(
            sessions(),
            central.router_checks(clock.clone()),
            &central.machine_text(),
            RouterFaults::default(),
            guard,
        )
        .await;
        let mut serving = tokio::task::JoinSet::new();

        // The Router serves its session calls on a private socket, never a port.
        let session_calls = private_socket(&broker_directory.join("mcp-session.sock"));
        let router_address = router.address;
        serving.spawn(async move {
            while let Ok((mut caller, _)) = session_calls.accept().await {
                tokio::spawn(async move {
                    let mut router = TcpStream::connect(router_address).await.unwrap();
                    let _ = tokio::io::copy_bidirectional(&mut caller, &mut router).await;
                });
            }
        });
        let machine = uuid_of(*central.machine.as_bytes());
        let url = feeds.person_link_url(&central);
        let config = FixtureConfig {
            enrollment: Some(FixtureEnrollment {
                service: SERVICE.parse().unwrap(),
                endpoint_ids: vec![ENDPOINT.to_owned()],
                person_link_url: Some(url.clone()),
            }),
            machine,
            organization: uuid_of(*central.organization.as_bytes()),
            person: uuid_of(*central.persons[0].as_bytes()),
            url,
            authorized_targets: [machine].into(),
            bearers: [Zeroizing::new(PERSON_BEARER.to_owned())].into(),
            bindings: bindings(&sessions()),
            floors: published_floors(&central),
            keys: published_keys(&central),
        };
        let (now, wait) = (clock.clone(), clock.clone());
        let broker_clock = FixtureClock {
            now_ms: Box::new(move || now.now_unix_ms()),
            wait_ms: Box::new(move |ms| {
                wait.sleep_until(wait.now().after(Duration::from_millis(ms)))
            }),
        };
        let (broker, listeners) =
            FixtureBroker::bind(&broker_directory, config, broker_clock).unwrap();
        serving.spawn(async move { broker.serve(listeners).await.unwrap() });
        Self {
            root,
            central,
            feeds,
            router,
            clock,
            guard,
            _home: home,
            _serving: serving,
        }
    }

    fn arguments(&self, flags: &[&str]) -> Vec<std::ffi::OsString> {
        let root = ["--router-root".into(), self.root.clone().into()];
        flags.iter().map(Into::into).chain(root).collect()
    }

    /// The daemon as `main` runs it: what it serves is what the Router described.
    async fn run_daemon(&self, authority_out: tokio::sync::oneshot::Sender<DaemonAuthority>) {
        let DaemonLaunchSource::LocalEnrollment(options) =
            parse_daemon_arguments(self.arguments(&["--auto"])).unwrap()
        else {
            panic!("--auto reads no config file")
        };
        let endpoint = BrokerEndpoint {
            path: self.root.join("broker/broker.sock"),
            authenticator: Arc::new(FixtureUidAuthenticator),
        };
        let launch = options
            .discover_launch(&endpoint, self.clock.as_ref())
            .await
            .unwrap();
        let (keys, fence) = launch.starting_authority().unwrap();
        let authority = DaemonAuthority::new(
            self.clock.clone(),
            launch.machine_id,
            launch.organization_id,
            keys,
            fence,
        );
        assert!(authority_out.send(authority.clone()).is_ok());
        let config = RegisteredDaemonConfig {
            bind: launch.bind,
            machine_id: launch.machine_text(),
            authority,
            profile: WindowProfile::Narrow,
            controls: NegativeControls::none(),
        };
        let registration = DaemonPeerRegistrationClient {
            endpoint,
            machine_id: uuid_of(*launch.machine_id.as_bytes()),
            organization_id: uuid_of(*launch.organization_id.as_bytes()),
        };
        let identity = MlDsa65DaemonIdentity::generate_ephemeral().unwrap();
        DaemonBridgeServer::serve_registered_with_ready(
            config,
            &identity,
            registration,
            std::future::pending(),
            |_| {},
        )
        .await
        .unwrap();
    }

    async fn call(&self, tool: &str, arguments: Value) -> Value {
        let (status, reply) = tool_call(&self.root.join("gw.sock"), tool, arguments).await;
        assert_eq!(status, 200, "{reply}");
        reply["result"]["structuredContent"].clone()
    }

    async fn page_kind(&self) -> Value {
        let arguments = json!({
            "target": forty(), "selector": { "kind": "newest" },
            "messageLimit": 5, "maxBytes": 512 * 1024,
        });
        self.call("session_read_page", arguments).await["kind"].clone()
    }

    /// Everything on disk under the Router's home, by relative path, but the broker's own
    /// record of the generations it handed out.
    fn files(&self) -> Vec<String> {
        let names = |directory: PathBuf| {
            std::fs::read_dir(directory)
                .unwrap()
                .map(|entry| entry.unwrap().path())
        };
        let mut found: Vec<String> = names(self.root.clone())
            .chain(names(self.root.join("broker")))
            .map(|path| {
                let relative = path.strip_prefix(&self.root).unwrap();
                relative.to_str().unwrap().to_owned()
            })
            .collect();
        found.retain(|path| !path.ends_with(".generation"));
        found.sort_unstable();
        found
    }

    /// Runs both binaries' automatic launches, then `story` once the gateway serves its
    /// socket. The story ends the gateway with `Stop`, which must end it cleanly.
    async fn while_serving(&self, story: impl AsyncFnOnce(GatewayControls)) {
        let (authority_out, authority) = tokio::sync::oneshot::channel::<DaemonAuthority>();
        let (signals, received) = mpsc::unbounded_channel();
        let (tell, told) = mpsc::unbounded_channel();
        let gateway_and_story = async {
            let authority = authority.await.unwrap();
            let mut changed = authority.subscribe();
            while authority.fence().feed_epoch.is_none() {
                changed.changed().await.unwrap();
            }
            let socket = self.root.join("gw.sock");
            let flags = ["--auto", "--socket", socket.to_str().unwrap()];
            let mut arguments = self.arguments(&flags);
            arguments.push("--staged-uid-only".into());
            let gateway = run_auto_launch(
                parse_auto_arguments(arguments).unwrap(),
                self.clock.clone(),
                Arc::new(FixtureUidAuthenticator),
                TestSignals(received),
                Arc::new(ToldEvents(tell)),
            );
            // The gateway asks for its first list only once its socket is bound.
            let (listing, release) = self.feeds.hold_next_list();
            let screen = async {
                listing.await.unwrap();
                release.send(()).unwrap();
                story(GatewayControls { signals, told }).await;
            };
            let (served, ()) = tokio::join!(gateway, screen);
            served.unwrap();
        };
        tokio::select! {
            () = gateway_and_story => {}
            () = self.run_daemon(authority_out) => panic!("the daemon ended first"),
            () = self.guard.sleep_until(self.guard.now().after(OUTCOME_LIMIT)) => {
                panic!("the chain hung")
            }
        }
    }
}

fn target(session_id: &str) -> Value {
    json!({
        "endpoint": { "serviceId": SERVICE, "endpointId": ENDPOINT },
        "sessionId": session_id,
    })
}

fn forty() -> Value {
    target(FORTY)
}

#[tokio::test]
async fn an_enrolled_mac_serves_list_page_search_and_prompt_with_no_config_file() {
    let mac = EnrolledMac::start().await;
    mac.while_serving(async |gateway| {
        let listed = mac.call("session_list", json!({})).await;
        let mut listed_sessions = listed["sessions"].as_array().unwrap().iter();
        assert!(
            listed_sessions.any(|session| session["title"] == "parser fix"),
            "{listed}"
        );

        assert_eq!(mac.page_kind().await, "ok");

        let search = json!({
            "scope": { "kind": "workspace", "endpoint": forty()["endpoint"] },
            "words": "message 5", "limit": 5,
        });
        let found = mac.call("session_search", search).await;
        // Two of the person's sessions hold a fifth message. The third that does is in a
        // workspace they were not granted.
        let hits: Vec<(&Value, &Value)> = found["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|hit| (&hit["target"], &hit["hit"]["itemId"]))
            .collect();
        let fifth = json!("item-0005");
        assert_eq!(
            hits,
            [(&forty(), &fifth), (&target(IN_MEMORY), &fifth)],
            "{found}"
        );

        let request = json!({
            "requestId": "01936b2e-1a2b-7c3d-8e4f-000000000001",
            "expiresAtMs": UTC_START_MS + 60_000,
            "action": {
                "kind": "queuePrompt", "parts": [{ "kind": "text", "text": "go" }], "settings": {}
            },
        });
        let submitted = json!({ "target": forty(), "request": request });
        let answer = mac.call("session_command_submit", submitted).await;
        assert_eq!(
            answer["outcome"],
            json!({ "kind": "onRecord", "receipt": 42 }),
            "{answer}"
        );

        // The Router took each call itself, on a ticket it verified.
        let seen = mac.router.snapshot();
        for tool in ["page", "search", "submit"] {
            let calls = seen.calls_of(tool);
            assert!(!calls.is_empty(), "{tool}");
            assert!(calls.iter().all(|call| call.admitted), "{calls:?}");
        }
        // Nothing but sockets: no config, bearer or key was ever written.
        assert_eq!(
            mac.files(),
            [
                "broker",
                "broker/broker.sock",
                "broker/mcp-session.sock",
                "broker/mint.sock",
                "gw.sock"
            ]
        );
        gateway.send(LifecycleEvent::Stop);
    })
    .await;
    assert!(!mac.root.join("gw.sock").exists());
}

/// The next re-ask on `broker`, left open for the test to answer.
async fn next_ask(broker: &UnixListener) -> UnixStream {
    let (mut asker, _) = broker.accept().await.unwrap();
    let request: BrokerOpeningRequest = read_control(&mut asker).await.unwrap();
    assert!(
        matches!(
            request,
            BrokerOpeningRequest::DescribeLocalEnrollment { .. }
        ),
        "a reload asked for something else"
    );
    asker
}

#[tokio::test]
async fn a_reload_waiting_on_the_router_blocks_neither_reads_nor_a_stop_and_moves_nothing() {
    let mac = EnrolledMac::start().await;
    mac.while_serving(async |mut gateway| {
        assert_eq!(mac.page_kind().await, "ok");
        // From here the test answers at the broker's path. Open subscriptions stay as they are.
        let path = mac.root.join("broker/broker.sock");
        std::fs::rename(&path, mac.root.join("broker/moved.sock")).unwrap();
        let broker = private_socket(&path);

        gateway.send(LifecycleEvent::Reload);
        let mut asker = next_ask(&broker).await;
        assert_eq!(mac.page_kind().await, "ok");

        // Another Mac's enrollment, with its own Person-Link, changes nothing the gateway
        // serves.
        let organization = uuid_of(*mac.central.organization.as_bytes());
        let elsewhere = LocalEnrollmentReply::Described {
            machine_id: fresh_id(UTC_START_MS),
            organization_id: organization,
            person_id: uuid_of(*mac.central.persons[0].as_bytes()),
            service_id: SERVICE.parse::<Uuid>().unwrap(),
            endpoint_ids: vec![ENDPOINT.to_owned()],
            person_link_url: Some(format!(
                "wss://elsewhere.invalid/v1/organizations/{organization}/ws/cli"
            )),
        };
        write_control(&mut asker, &elsewhere).await.unwrap();

        // Refused as another Mac's, before its Person-Link was looked at.
        assert_eq!(
            gateway.next_reload_refusal().await,
            "the machine id changed"
        );
        assert_eq!(mac.page_kind().await, "ok");

        gateway.send(LifecycleEvent::Reload);
        let _unanswered = next_ask(&broker).await;
        assert_eq!(mac.page_kind().await, "ok");
        gateway.send(LifecycleEvent::Stop);
    })
    .await;
}
