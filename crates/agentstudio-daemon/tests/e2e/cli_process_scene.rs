//! One run of the two shipped binaries as separate OS processes (gw/DEL-02 CLI wiring): the
//! real `agentstudio-daemon` and the real `agentstudio-gateway --remote-link`, each started
//! from a config file this scene writes, talking ML-DSA-65 tokio-quiche over loopback UDP.
//! In this process: Central (it signs the ticket and keeps the fences), the fake
//! `/mcp/session` Router behind the daemon, and Central's session list.
//!
//! Both binaries are signed builds of the current sources. The daemon is this package's
//! binary: Cargo builds it for this suite and the workspace's signing runner signs it before
//! the test binary starts. The gateway is another package's binary, so the scene builds and
//! signs it itself (`fresh_gateway_program`).
//!
//! Time: both processes start their one clock at Central's `UTC_START_MS` (their config's
//! `utc_origin_unix_ms`), so the tickets Central signs at that instant hold in every
//! process; nothing reads the wall clock. The guard clock only bounds a wait so a hang fails.

use crate::signed_process::{RunningProcess, fresh_gateway_program, peer_config, write_json};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use agentstudio_daemon::daemon_cli_config::{
    AuthorityFenceConfig, DaemonCliConfig, VerifyingKeyConfig, WorkspaceAuthEpochConfig,
};
use agentstudio_gateway::remote::remote_cli_config::{
    RemoteEndpointConfig, RemoteLinkConfig, WorkspaceTicketText,
};
use agentstudio_gateway_contract::session_list_wire::ListedSession;
use agentstudio_link_core::AuthorityFenceState;
use agentstudio_link_quiche::{
    LinkClock, MlDsa65DaemonIdentity, TokioLinkClock, UNREAD_UNIX_ORIGIN_MS,
};
use base64::Engine as _;
use rustix::process::Signal;

use uuid::Uuid;

use crate::central_list_fixture::CentralListFixture;
use crate::central_ticket_fixture::{Central, UTC_START_MS, workspace};
use crate::fake_session_router::{FakeSessionRouter, RouterFaults};
use crate::live_link_scene::{FORTY, OUTCOME_LIMIT, QUIET, sessions, target};

/// The key the gateway's config pins for the daemon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinnedKey {
    /// The daemon's own key, as Central's record publishes it.
    Daemons,
    /// Another ML-DSA-65 key: a record the far end cannot prove (R40).
    Another,
}

pub fn uuid_of(bytes: [u8; 16]) -> Uuid {
    Uuid::from_bytes(bytes)
}

/// The fences as the daemon's config writes them.
fn fence_config(fence: &AuthorityFenceState) -> AuthorityFenceConfig {
    AuthorityFenceConfig {
        feed_epoch: fence.feed_epoch.map(|epoch| epoch.id()),
        organization_revision: fence.organization_revision,
        person_revisions: fence
            .person_revisions
            .iter()
            .map(|(person, revision)| (uuid_of(*person.as_bytes()), *revision))
            .collect(),
        workspace_auth_epochs: fence
            .workspace_auth_epochs
            .iter()
            .map(|((person, workspace), epoch)| WorkspaceAuthEpochConfig {
                person_id: uuid_of(*person.as_bytes()),
                workspace_id: uuid_of(*workspace.as_bytes()),
                epoch: *epoch,
            })
            .collect(),
        allowance_generations: fence
            .allowance_generations
            .iter()
            .map(|(workspace, generation)| (uuid_of(*workspace.as_bytes()), *generation))
            .collect(),
        removed_kids: fence
            .removed_kids
            .iter()
            .map(|kid| uuid_of(*kid.as_bytes()))
            .collect(),
        daemon_identity_generation: fence.daemon_identity_generation,
    }
}

pub fn staged_daemon_config(
    central: &Central,
    router: std::net::SocketAddr,
    directory: &Path,
    session_workspaces: BTreeMap<String, Uuid>,
    bind: std::net::SocketAddr,
    utc_origin_unix_ms: Option<u64>,
) -> DaemonCliConfig {
    DaemonCliConfig {
        bind,
        router: Some(router),
        router_broker: None,
        machine_id: uuid_of(*central.machine.as_bytes()),
        organization_id: uuid_of(*central.organization.as_bytes()),
        serving_generation: 1,
        cert_pem_path: None,
        key_pem_path: None,
        peer_public_key_out: Some(
            directory
                .canonicalize()
                .unwrap()
                .join("daemon-peer.pub.json"),
        ),
        central_authority_link: None,
        central_person_authority_link: None,
        key_set_generation: Some(1),
        verifying_keys: Some(vec![VerifyingKeyConfig {
            kid: uuid_of(*central.kid.as_bytes()),
            public_key_base64: base64::engine::general_purpose::STANDARD
                .encode(central.signing_public_key()),
        }]),
        authority_fence: Some(fence_config(&central.fence(1))),
        session_log_path: None,
        sessions: session_workspaces,
        utc_origin_unix_ms,
    }
}

/// One run: Central, the Router and Central's list here; the daemon and the gateway as
/// processes.
pub struct CliProcessScene {
    pub central: Central,
    pub guard: TokioLinkClock,
    pub router: FakeSessionRouter,
    pub central_list: CentralListFixture,
    pub daemon: RunningProcess,
    pub daemon_config: DaemonCliConfig,
    daemon_config_path: PathBuf,
    pub gateway: RunningProcess,
    pub gateway_config: RemoteLinkConfig,
    gateway_config_path: PathBuf,
    pub socket: PathBuf,
    _directory: tempfile::TempDir,
}

impl CliProcessScene {
    /// Starts the daemon and waits for it to listen, then launches the gateway pinned to
    /// `pinned`, without waiting for it.
    pub async fn launch(pinned: PinnedKey) -> Self {
        Self::launch_configured(pinned, |_| {}).await
    }

    pub async fn launch_configured(
        pinned: PinnedKey,
        configure: impl FnOnce(&mut RemoteLinkConfig),
    ) -> Self {
        Self::launch_in(
            pinned,
            configure,
            tempfile::Builder::new()
                .prefix("gw")
                .rand_bytes(6)
                .tempdir()
                .unwrap(),
        )
        .await
    }

    pub async fn launch_in(
        pinned: PinnedKey,
        configure: impl FnOnce(&mut RemoteLinkConfig),
        directory: tempfile::TempDir,
    ) -> Self {
        let central = Central::new();
        let guard = TokioLinkClock::starting_now(UNREAD_UNIX_ORIGIN_MS);
        let router_clock: std::sync::Arc<dyn LinkClock> =
            std::sync::Arc::new(TokioLinkClock::starting_now(UTC_START_MS));
        let fixture_sessions = sessions();
        let session_workspaces: BTreeMap<String, Uuid> = fixture_sessions
            .iter()
            .filter_map(|session| {
                Some((
                    session.session_id.clone(),
                    uuid_of(*session.workspace?.as_bytes()),
                ))
            })
            .collect();
        // Every session the Router keeps, at attachment generation 1, so the gateway reads
        // each and the daemon alone decides which it admits.
        let link_sessions: BTreeMap<String, u64> = fixture_sessions
            .iter()
            .map(|session| (session.session_id.clone(), 1))
            .collect();
        let router = FakeSessionRouter::start(
            fixture_sessions,
            central.router_checks(router_clock),
            &central.machine_text(),
            RouterFaults::default(),
            guard,
        )
        .await;
        let listed = |id: &str, title: &str| ListedSession {
            session_state: None,
            registered_at_ms: None,
            machine_label: None,
            endpoint: None,
            workspace_id: None,
            machine_id: central.machine_text(),
            session_id: id.to_owned(),
            title: title.to_owned(),
        };
        let central_list = CentralListFixture::start(vec![
            listed(FORTY, "parser fix"),
            listed(QUIET, "release notes"),
        ])
        .await;

        // Owner-private, short enough for a Unix socket path.
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let daemon_config = staged_daemon_config(
            &central,
            router.address,
            directory.path(),
            session_workspaces,
            "127.0.0.1:0".parse().unwrap(),
            Some(UTC_START_MS),
        );
        let daemon_config_path = directory.path().join("daemon.json");
        crate::fixture_isolation::isolated_config(&daemon_config);
        write_json(&daemon_config_path, &daemon_config);
        let mut daemon = RunningProcess::spawn(
            "agentstudio-daemon",
            Path::new(env!("CARGO_BIN_EXE_agentstudio-daemon")),
            &["--config", daemon_config_path.to_str().unwrap()],
        );
        let daemon_address = daemon
            .line_starting("daemon-ready addr=", &guard)
            .await
            .parse()
            .unwrap();

        let pinned_key = match pinned {
            PinnedKey::Daemons => {
                crate::signed_process::diagnostic_key(directory.path(), daemon_address, 1, &central)
            }
            PinnedKey::Another => MlDsa65DaemonIdentity::generate_ephemeral()
                .unwrap()
                .raw_public_key()
                .to_vec(),
        };
        // Keep the ordinary launcher name when it fits Darwin's sockaddr_un.
        let mut socket = directory.path().join("gateway.sock");
        if socket.as_os_str().len() >= 104 {
            socket = directory.path().join("g");
        }
        let endpoint = target(FORTY).endpoint;
        let mut gateway_config = RemoteLinkConfig {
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
            peer: Some(peer_config(&central.record(&pinned_key, 1, daemon_address))),
            workspace_ticket: Some(ticket_text(&central, 0)),
            central_person_link: None,
            central_session_list: Some(central_list.address),
            sessions: link_sessions,
            utc_origin_unix_ms: Some(UTC_START_MS),
        };
        configure(&mut gateway_config);
        let gateway_config_path = directory.path().join("gateway.json");
        write_json(&gateway_config_path, &gateway_config);
        let gateway = RunningProcess::spawn(
            "agentstudio-gateway",
            &fresh_gateway_program(),
            &["--remote-link", gateway_config_path.to_str().unwrap()],
        );
        Self {
            central,
            guard,
            router,
            central_list,
            daemon,
            daemon_config,
            daemon_config_path,
            gateway,
            gateway_config,
            gateway_config_path,
            socket,
            _directory: directory,
        }
    }

    /// Both processes up, the gateway serving on its socket.
    pub async fn serving() -> Self {
        let mut scene = Self::launch(PinnedKey::Daemons).await;
        scene
            .gateway
            .line_starting("gateway-ready socket=", &scene.guard)
            .await;
        scene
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

    /// Changes the daemon's config file, sends `SIGHUP` and waits for the daemon to say it
    /// reloaded.
    pub async fn reload_daemon(&mut self, change: impl FnOnce(&mut DaemonCliConfig)) {
        change(&mut self.daemon_config);
        crate::fixture_isolation::isolated_config(&self.daemon_config);
        write_json(&self.daemon_config_path, &self.daemon_config);
        self.daemon.signal(Signal::HUP);
        self.daemon
            .line_starting("daemon-reloaded", &self.guard)
            .await;
    }

    /// Writes a ticket Central signed `issued_after_ms` after the start into the gateway's
    /// config, sends `SIGHUP`, and waits for the gateway to send it on the link.
    pub async fn refresh_gateway_ticket(&mut self, issued_after_ms: u64) {
        self.gateway_config.workspace_ticket = Some(ticket_text(&self.central, issued_after_ms));
        write_json(&self.gateway_config_path, &self.gateway_config);
        self.gateway.signal(Signal::HUP);
        self.gateway
            .line_starting("gateway-ticket-refresh-sent", &self.guard)
            .await;
    }

    /// Central revokes person 0's access to workspace 0: the Router's own authority hears it
    /// here, and the daemon's through its config and `SIGHUP`.
    pub async fn revoke_workspace(&mut self) {
        let person = self.central.persons[0];
        let change = move |fence: &mut AuthorityFenceState| {
            fence
                .workspace_auth_epochs
                .insert((person, workspace(0)), 2);
        };
        self.router.update_fence(change);
        let mut fence = self.central.fence(1);
        change(&mut fence);
        let revoked = fence_config(&fence);
        self.reload_daemon(|config| config.authority_fence = Some(revoked))
            .await;
    }
}

/// Central's ticket for person 0 on workspace 0, signed `issued_after_ms` after the start.
fn ticket_text(central: &Central, issued_after_ms: u64) -> WorkspaceTicketText {
    let ticket = central.ticket(&[workspace(0)], UTC_START_MS + issued_after_ms);
    WorkspaceTicketText(String::from_utf8(ticket.as_bytes().to_vec()).unwrap())
}
