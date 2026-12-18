//! One run of the two shipped binaries on Central's live feeds (gw/DEL-02, gw/DEL-04 over
//! `sessions/DEL-22` and `sessions/DEL-23`): the real `agentstudio-daemon` reading its ticket
//! authority from Central's Machine-Link, with no keys or fences in its config, and the real
//! `agentstudio-gateway --remote-link` asking Central's Person-Link for its ticket and its
//! session list, with no ticket and no sessions in its config. In this process: Central's two
//! routes (`CentralLinkFixture`) and the fake `/mcp/session` Router behind the daemon, which
//! verifies every ticket itself.
//!
//! Both binaries are the signed builds `cli_process_scene` launches, and both clocks start at
//! Central's `UTC_START_MS`. The guard clock only bounds a wait so a hang fails.

use std::collections::BTreeMap;
use std::net::{SocketAddr, UdpSocket};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agentstudio_daemon::daemon_cli_config::{
    CentralMachineLinkConfig, DaemonCliConfig, MachineTokenText,
};
use agentstudio_gateway::remote::remote_cli_config::{
    BearerTokenText, CentralPersonLinkConfig, PeerRecordConfig, RemoteEndpointConfig,
    RemoteLinkConfig,
};
use agentstudio_link_quiche::{LinkClock, TokioLinkClock, UNREAD_UNIX_ORIGIN_MS};
use hyper::StatusCode;
use rustix::process::Signal;
use serde_json::Value;
use uuid::Uuid;

use crate::central_link_fixture::{CentralLinkFixture, MACHINE_TOKEN, PERSON_BEARER};
use crate::central_ticket_fixture::{Central, UTC_START_MS};
use crate::cli_process_scene::uuid_of;
use crate::fake_router_sessions::FakeSession;
use crate::fake_session_router::{FakeSessionRouter, RouterFaults};
use crate::gateway_socket_client::tool_call;
use crate::live_link_scene::{FORTY, OUTCOME_LIMIT, sessions, target};
use crate::signed_process::{RunningProcess, fresh_gateway_program, peer_config, write_json};

#[derive(Clone, Copy)]
pub enum FeedMode {
    Machine,
    #[cfg(feature = "staged-bearer-file")]
    Person {
        wrong_scope: bool,
        throttle: bool,
    },
}

/// Central, the Router and the daemon; the gateway once launched.
pub struct CentralFeedsScene {
    pub central: Arc<Central>,
    pub guard: TokioLinkClock,
    pub router: FakeSessionRouter,
    pub feeds: CentralLinkFixture,
    pub daemon: RunningProcess,
    pub gateway: Option<RunningProcess>,
    pub socket: PathBuf,
    router_clock: Arc<dyn LinkClock>,
    daemon_config: DaemonCliConfig,
    daemon_config_path: PathBuf,
    gateway_config: RemoteLinkConfig,
    gateway_config_path: PathBuf,
    directory: tempfile::TempDir,
}

impl CentralFeedsScene {
    /// Starts Central and the Router, then the daemon on Central's Machine-Link, and waits for
    /// it to listen. `hold_ready` keeps the feed's first session from becoming whole.
    pub async fn with_daemon(hold_ready: bool) -> Self {
        Self::start_daemon(hold_ready, sessions(), None, FeedMode::Machine).await
    }

    pub async fn with_session_log(path: PathBuf, fixture_sessions: Vec<FakeSession>) -> Self {
        Self::start_daemon(
            false,
            fixture_sessions,
            Some(path.canonicalize().unwrap()),
            FeedMode::Machine,
        )
        .await
    }

    #[cfg(feature = "staged-bearer-file")]
    pub async fn person_feed(wrong_scope: bool, throttle: bool) -> Self {
        Self::start_daemon(
            false,
            sessions(),
            None,
            FeedMode::Person {
                wrong_scope,
                throttle,
            },
        )
        .await
    }

    #[cfg(feature = "staged-bearer-file")]
    pub fn bearer_path(&self) -> PathBuf {
        self.directory.path().canonicalize().unwrap().join("bearer")
    }

    async fn start_daemon(
        hold_ready: bool,
        fixture_sessions: Vec<FakeSession>,
        session_log_path: Option<PathBuf>,
        mode: FeedMode,
    ) -> Self {
        let central = Arc::new(Central::new());
        let guard = TokioLinkClock::starting_now(UNREAD_UNIX_ORIGIN_MS);
        let router_clock: Arc<dyn LinkClock> = Arc::new(TokioLinkClock::starting_now(UTC_START_MS));
        let session_workspaces: BTreeMap<String, Uuid> = fixture_sessions
            .iter()
            .filter(|_| session_log_path.is_none())
            .filter_map(|session| {
                Some((
                    session.session_id.clone(),
                    uuid_of(*session.workspace?.as_bytes()),
                ))
            })
            .collect();
        let feeds =
            CentralLinkFixture::start(central.clone(), fixture_sessions.clone(), hold_ready).await;
        let router = FakeSessionRouter::start(
            fixture_sessions,
            central.router_checks(router_clock.clone()),
            &central.machine_text(),
            RouterFaults::default(),
            guard,
        )
        .await;

        // Honor an isolated TMPDIR when the socket path fits macOS's 104-byte sun_path.
        let root = std::env::temp_dir();
        let root = if root.join("cfXXXXXX/gw").as_os_str().len() < 104 {
            root
        } else {
            PathBuf::from("/tmp")
        };
        let directory = tempfile::Builder::new()
            .prefix("cf")
            .rand_bytes(6)
            .tempdir_in(root)
            .unwrap();
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let daemon_config = DaemonCliConfig {
            bind: "127.0.0.1:0".parse().unwrap(),
            router: Some(router.address),
            router_broker: None,
            machine_id: uuid_of(*central.machine.as_bytes()),
            organization_id: uuid_of(*central.organization.as_bytes()),
            serving_generation: 1,
            cert_pem_path: None,
            key_pem_path: None,
            peer_public_key_out: Some(
                directory
                    .path()
                    .canonicalize()
                    .unwrap()
                    .join("daemon-peer.pub.json"),
            ),
            central_person_authority_link: None,
            central_authority_link: Some(CentralMachineLinkConfig {
                url: feeds.machine_link_url(&central),
                machine_token: MachineTokenText(MACHINE_TOKEN.to_owned()),
            }),
            key_set_generation: None,
            verifying_keys: None,
            authority_fence: None,
            session_log_path,
            sessions: session_workspaces,
            utc_origin_unix_ms: Some(UTC_START_MS),
        };
        let daemon_config_path = directory.path().join("daemon.json");
        let daemon_config = match mode {
            FeedMode::Machine => daemon_config,
            #[cfg(feature = "staged-bearer-file")]
            FeedMode::Person {
                wrong_scope,
                throttle,
            } => {
                use crate::central_link_fixture::person_feed_fixture::TOKENS;
                use agentstudio_daemon::daemon_cli_config::CentralPersonAuthorityLinkConfig;
                use std::io::Write as _;
                use std::os::unix::fs::OpenOptionsExt;
                let path = directory.path().canonicalize().unwrap().join("bearer");
                crate::fixture_isolation::isolated_path(&path);
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&path)
                    .unwrap()
                    .write_all(TOKENS[0].as_bytes())
                    .unwrap();
                let mut record = feeds.record.lock().unwrap();
                record.authority.wrong_scope = wrong_scope;
                record.authority.throttle = throttle;
                DaemonCliConfig {
                    central_authority_link: None,
                    central_person_authority_link: Some(CentralPersonAuthorityLinkConfig {
                        url: feeds.person_link_url(&central),
                        person_id: central.persons[0].to_string(),
                        bearer_file: Some(path),
                    }),
                    ..daemon_config
                }
            }
        };
        crate::fixture_isolation::isolated_config(&daemon_config);
        if daemon_config.session_log_path.is_some() {
            let mut config = serde_json::to_value(&daemon_config).unwrap();
            config.as_object_mut().unwrap().remove("sessions");
            write_json(&daemon_config_path, &config);
        } else {
            write_json(&daemon_config_path, &daemon_config);
        }
        let (daemon, daemon_address) = launch_daemon(&daemon_config_path, &guard).await;

        let socket = directory.path().join("gw");
        let endpoint = target(FORTY).endpoint;
        let gateway_config = RemoteLinkConfig {
            extra_endpoints: vec![],
            session_endpoints: Default::default(),
            staged_peer_policy: None,
            peer_auth: Some(
                agentstudio_gateway::remote::remote_cli_config::StagedPeerAuth::StagedUidOnly,
            ),
            socket: socket.clone(),
            endpoint: RemoteEndpointConfig {
                service_id: endpoint.service_id,
                endpoint_id: endpoint.endpoint_id,
            },
            machine_id: uuid_of(*central.machine.as_bytes()),
            router_broker: None,
            peer: Some(peer_config(&central.record(
                &crate::signed_process::diagnostic_key(
                    directory.path(),
                    daemon_address,
                    1,
                    &central,
                ),
                1,
                daemon_address,
            ))),
            workspace_ticket: None,
            central_person_link: Some(CentralPersonLinkConfig {
                url: feeds.person_link_url(&central),
                bearer_token: Some(BearerTokenText(PERSON_BEARER.to_owned())),
                bearer_file: None,
                workspace_ids: None,
            }),
            central_session_list: None,
            sessions: BTreeMap::new(),
            utc_origin_unix_ms: Some(UTC_START_MS),
        };
        let gateway_config_path = directory.path().join("gateway.json");
        write_json(&gateway_config_path, &gateway_config);
        Self {
            central,
            guard,
            router,
            feeds,
            daemon,
            gateway: None,
            socket,
            daemon_config,
            router_clock,
            daemon_config_path,
            gateway_config,
            gateway_config_path,
            directory,
        }
    }

    pub fn reload_daemon(&mut self, change: impl FnOnce(&mut DaemonCliConfig)) {
        change(&mut self.daemon_config);
        crate::fixture_isolation::isolated_config(&self.daemon_config);
        replace_json(&self.daemon_config_path, &self.daemon_config);
        self.daemon.signal(Signal::HUP);
    }

    pub fn reload_gateway(&mut self, change: impl FnOnce(&mut CentralPersonLinkConfig)) {
        change(self.gateway_config.central_person_link.as_mut().unwrap());
        replace_json(&self.gateway_config_path, &self.gateway_config);
        self.gateway().signal(Signal::HUP);
    }

    /// Each proposed replacement starts from the launch config, even after a refusal.
    pub fn propose_gateway_reload(&mut self, change: impl FnOnce(&mut RemoteLinkConfig)) {
        let mut candidate = self.gateway_config.clone();
        change(&mut candidate);
        replace_json(&self.gateway_config_path, &candidate);
        self.gateway().signal(Signal::HUP);
    }

    pub fn gateway_peer(&self) -> PeerRecordConfig {
        self.gateway_config.peer.clone().unwrap()
    }

    /// The first daemon has exited. Give its successor a separate Router call record,
    /// so an old or cached response cannot establish that the new daemon served the read.
    async fn launch_replacement(&mut self) -> SocketAddr {
        self.router = FakeSessionRouter::start(
            sessions(),
            self.central.router_checks(self.router_clock.clone()),
            &self.central.machine_text(),
            RouterFaults::default(),
            self.guard,
        )
        .await;
        self.daemon_config.router = Some(self.router.address);
        crate::fixture_isolation::isolated_config(&self.daemon_config);
        replace_json(&self.daemon_config_path, &self.daemon_config);
        let (mut daemon, address) = launch_daemon(&self.daemon_config_path, &self.guard).await;
        daemon
            .printed("daemon-central-authority-ready", &self.guard)
            .await;
        self.daemon = daemon;
        address
    }

    pub async fn restart_same_address_new_ephemeral_key(&mut self) -> PeerRecordConfig {
        self.daemon_config.bind = self.gateway_peer().address;
        let replacement = self.launch_generation_two().await;
        assert_eq!(replacement.address, self.gateway_peer().address);
        replacement
    }

    pub async fn restart_rotated_peer(&mut self) -> PeerRecordConfig {
        // Reserve the old port until the OS assigns the replacement its ephemeral port.
        let previous = UdpSocket::bind(self.gateway_peer().address).unwrap();
        let replacement = self.launch_generation_two().await;
        assert_ne!(
            replacement.address.port(),
            previous.local_addr().unwrap().port()
        );
        replacement
    }

    async fn launch_generation_two(&mut self) -> PeerRecordConfig {
        self.daemon_config.serving_generation = 2;
        let address = self.launch_replacement().await;
        let replacement = peer_config(&self.central.record(
            &crate::signed_process::diagnostic_key(
                self.directory.path(),
                address,
                2,
                &self.central,
            ),
            2,
            address,
        ));
        assert!(replacement.public_key_base64 != self.gateway_peer().public_key_base64);
        replacement
    }

    /// Launches the gateway, without waiting for it.
    pub fn launch_gateway(&mut self) -> &mut RunningProcess {
        let gateway = RunningProcess::spawn(
            "agentstudio-gateway",
            &fresh_gateway_program(),
            &["--remote-link", self.gateway_config_path.to_str().unwrap()],
        );
        self.gateway.insert(gateway)
    }

    pub fn gateway(&mut self) -> &mut RunningProcess {
        self.gateway
            .as_mut()
            .expect("the gateway was never launched")
    }

    /// Both processes up: the daemon's feed whole, the gateway serving on its socket.
    pub async fn serving() -> Self {
        let mut scene = Self::with_daemon(false).await;
        scene.start_gateway().await;
        scene
    }

    pub async fn start_gateway(&mut self) {
        self.daemon
            .printed("daemon-central-authority-ready", &self.guard)
            .await;
        let guard = self.guard;
        self.launch_gateway()
            .line_starting("gateway-ready socket=", &guard)
            .await;
    }

    /// Bounds `work` by the guard, so a hang fails.
    pub async fn bounded<T>(&self, what: &str, work: impl Future<Output = T>) -> T {
        let limit = self
            .guard
            .sleep_until(self.guard.now().after(OUTCOME_LIMIT));
        tokio::select! {
            done = work => done,
            () = limit => panic!("no answer: {what}"),
        }
    }

    /// One tool call on the gateway's socket; its structured answer.
    pub async fn call(&self, tool: &str, arguments: Value) -> Value {
        let (status, reply) = self
            .bounded(tool, tool_call(&self.socket, tool, arguments))
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        reply["result"]["structuredContent"].clone()
    }
}

async fn launch_daemon(path: &Path, guard: &TokioLinkClock) -> (RunningProcess, SocketAddr) {
    let mut daemon = RunningProcess::spawn(
        "agentstudio-daemon",
        Path::new(env!("CARGO_BIN_EXE_agentstudio-daemon")),
        &["--config", path.to_str().unwrap()],
    );
    let address = daemon
        .line_starting("daemon-ready addr=", guard)
        .await
        .parse()
        .unwrap();
    (daemon, address)
}

fn replace_json(path: &Path, config: &impl serde::Serialize) {
    let pending = path.with_extension("pending");
    write_json(&pending, config);
    std::fs::rename(pending, path).unwrap();
}
