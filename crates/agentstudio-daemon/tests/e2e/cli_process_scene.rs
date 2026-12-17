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

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};

use agentstudio_daemon::daemon_cli_config::{
    AuthorityFenceConfig, DaemonCliConfig, VerifyingKeyConfig, WorkspaceAuthEpochConfig,
};
use agentstudio_gateway::remote::remote_cli_config::{
    PeerRecordConfig, RemoteEndpointConfig, RemoteLinkConfig, WorkspaceTicketText,
};
use agentstudio_gateway_contract::session_list_wire::ListedSession;
use agentstudio_link_core::{AuthorityFenceState, PeerIdentityRecord};
use agentstudio_link_quiche::{
    LinkClock, MlDsa65DaemonIdentity, TokioLinkClock, UNREAD_UNIX_ORIGIN_MS,
};
use base64::Engine as _;
use rustix::process::{Pid, Signal, kill_process};
use tokio::sync::mpsc;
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

/// One launched binary: its stderr and stdout lines, read as they come.
pub struct RunningProcess {
    name: &'static str,
    child: Child,
    lines: mpsc::UnboundedReceiver<String>,
    pub seen: Vec<String>,
}

/// Drains `pipe` for the process's life, so a chatty process never blocks on it.
fn drain_lines(pipe: impl std::io::Read + Send + 'static, sender: mpsc::UnboundedSender<String>) {
    std::thread::spawn(move || {
        for line in BufReader::new(pipe).lines() {
            let Ok(line) = line else { return };
            if sender.send(line).is_err() {
                return;
            }
        }
    });
}

impl RunningProcess {
    pub fn spawn(name: &'static str, program: &Path, arguments: &[&str]) -> Self {
        let mut child = Command::new(program)
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (sender, lines) = mpsc::unbounded_channel();
        drain_lines(child.stderr.take().unwrap(), sender.clone());
        drain_lines(child.stdout.take().unwrap(), sender);
        Self {
            name,
            child,
            lines,
            seen: Vec::new(),
        }
    }

    /// The rest of the first line from here on that starts with `prefix`; a hang past the
    /// guard, or the process ending first, fails.
    pub async fn line_starting(&mut self, prefix: &str, guard: &TokioLinkClock) -> String {
        let mut limit = guard.sleep_until(guard.now().after(OUTCOME_LIMIT));
        loop {
            let line = tokio::select! {
                line = self.lines.recv() => line,
                () = &mut limit => panic!("{} never printed {prefix:?}: {:?}", self.name, self.seen),
            };
            let Some(line) = line else {
                panic!("{} ended before {prefix:?}: {:?}", self.name, self.seen);
            };
            self.seen.push(line.clone());
            if let Some(rest) = line.strip_prefix(prefix) {
                return rest.to_owned();
            }
        }
    }

    /// As `line_starting`, but a line already read counts: for an event that may come before
    /// or after the line the case last waited for.
    pub async fn printed(&mut self, prefix: &str, guard: &TokioLinkClock) -> String {
        let already = self
            .seen
            .iter()
            .find_map(|line| line.strip_prefix(prefix).map(str::to_owned));
        match already {
            Some(rest) => rest,
            None => self.line_starting(prefix, guard).await,
        }
    }

    /// Reads to the end of the process's stderr, then its exit status.
    pub async fn exit_status(&mut self, guard: &TokioLinkClock) -> ExitStatus {
        let mut limit = guard.sleep_until(guard.now().after(OUTCOME_LIMIT));
        loop {
            tokio::select! {
                line = self.lines.recv() => match line {
                    Some(line) => self.seen.push(line),
                    None => return self.child.wait().unwrap(),
                },
                () = &mut limit => panic!("{} never ended: {:?}", self.name, self.seen),
            }
        }
    }

    pub fn signal(&self, signal: Signal) {
        kill_process(Pid::from_child(&self.child), signal).unwrap();
    }
}

impl Drop for RunningProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The gateway binary, built from the current sources and signed. Cargo names only this
/// package's binaries to its tests, and a run that builds only this package's targets leaves
/// another package's binary as it last was; a stale gateway would make this suite prove old
/// code. So, locally, the scene asks Cargo for the gateway (a no-op when it is fresh), into
/// the same profile directory as the daemon, then signs it the way the repository signs a
/// binary another process starts.
///
/// In CI the workspace run (`cargo nextest run --workspace`) has already built the gateway in
/// this profile before any test starts, and nothing there signs; a nested `cargo build` per
/// test only contends for the build lock and starves its neighbours. So under `CI` the scene
/// takes the built binary as it is and never runs Cargo, and a missing one fails at once.
pub fn fresh_gateway_program() -> PathBuf {
    let program =
        Path::new(env!("CARGO_BIN_EXE_agentstudio-daemon")).with_file_name("agentstudio-gateway");
    if std::env::var_os("CI").is_some() {
        assert!(
            program.is_file(),
            "CI must build agentstudio-gateway before this suite runs (cargo nextest run --workspace): {}",
            program.display()
        );
        return program;
    }
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let built = Command::new(cargo)
        .current_dir(&workspace)
        .args([
            "build",
            "--quiet",
            "-p",
            "agentstudio-gateway",
            "--bin",
            "agentstudio-gateway",
        ])
        .status()
        .unwrap();
    assert!(
        built.success(),
        "building agentstudio-gateway failed: {built:?}"
    );
    let signed = Command::new(workspace.join("scripts/tooling/cargo_debug_signing_runner.sh"))
        .arg("--sign-only")
        .arg(&program)
        .status()
        .unwrap();
    assert!(
        signed.success(),
        "signing agentstudio-gateway failed: {signed:?}"
    );
    program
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

pub fn peer_config(record: &PeerIdentityRecord) -> PeerRecordConfig {
    PeerRecordConfig {
        address: record.address,
        public_key_base64: base64::engine::general_purpose::STANDARD.encode(&record.public_key),
        identity_key_id: record.identity_key_id,
        generation: record.generation,
        machine_id: record.machine_id,
        organization_id: record.organization_id,
        not_after_unix_ms: record.not_after_unix_ms,
    }
}

pub fn write_json(path: &Path, value: &impl serde::Serialize) {
    std::fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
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
        let directory = tempfile::tempdir_in("/tmp").unwrap();
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let identity =
            MlDsa65DaemonIdentity::generate(directory.path(), "agentstudio-daemon").unwrap();
        let daemon_config = DaemonCliConfig {
            bind: "127.0.0.1:0".parse().unwrap(),
            router: router.address,
            machine_id: uuid_of(*central.machine.as_bytes()),
            organization_id: uuid_of(*central.organization.as_bytes()),
            serving_generation: 1,
            cert_pem_path: identity.tls_files().certificate.clone(),
            key_pem_path: identity.tls_files().private_key.clone(),
            central_authority_link: None,
            key_set_generation: Some(1),
            verifying_keys: Some(vec![VerifyingKeyConfig {
                kid: uuid_of(*central.kid.as_bytes()),
                public_key_base64: base64::engine::general_purpose::STANDARD
                    .encode(central.signing_public_key()),
            }]),
            authority_fence: Some(fence_config(&central.fence(1))),
            session_log_path: None,
            sessions: session_workspaces,
            utc_origin_unix_ms: Some(UTC_START_MS),
        };
        let daemon_config_path = directory.path().join("daemon.json");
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
            PinnedKey::Daemons => identity.raw_public_key().to_vec(),
            PinnedKey::Another => MlDsa65DaemonIdentity::generate(directory.path(), "impostor")
                .unwrap()
                .raw_public_key()
                .to_vec(),
        };
        let socket = directory.path().join("gateway.sock");
        let endpoint = target(FORTY).endpoint;
        let gateway_config = RemoteLinkConfig {
            socket: socket.clone(),
            endpoint: RemoteEndpointConfig {
                service_id: endpoint.service_id,
                endpoint_id: endpoint.endpoint_id,
            },
            machine_id: uuid_of(*central.machine.as_bytes()),
            peer: peer_config(&central.record(&pinned_key, 1, daemon_address)),
            workspace_ticket: Some(ticket_text(&central, 0)),
            central_person_link: None,
            central_session_list: Some(central_list.address),
            sessions: link_sessions,
            utc_origin_unix_ms: Some(UTC_START_MS),
        };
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
