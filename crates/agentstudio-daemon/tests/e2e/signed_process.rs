//! Launch and collect the signed CLI fixtures with bounded waits.
use crate::live_link_scene::OUTCOME_LIMIT;
use agentstudio_gateway::remote::remote_cli_config::PeerRecordConfig;
use agentstudio_link_core::PeerIdentityRecord;
use agentstudio_link_quiche::{LinkClock, TokioLinkClock};
use base64::Engine as _;
#[cfg(feature = "staged-authority")]
use rustix::process::{Pid, Signal, kill_process};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::OnceLock;
use tokio::sync::mpsc;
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
        Self::spawn_with_env(name, program, arguments, &[])
    }
    pub fn spawn_with_env(
        name: &'static str,
        program: &Path,
        arguments: &[&str],
        vars: &[(&str, &str)],
    ) -> Self {
        // A different Nextest process can rebuild the same variant between
        // our lookup and spawn. Wait for its signature and keep the path stable
        // through verification and exec, without serializing the running tests.
        let launch_guard = [STAGED_GATEWAY_BIN.get(), DEFAULT_GATEWAY_BIN.get()]
            .into_iter()
            .flatten()
            .find(|cached| cached.as_path() == program)
            .map(|cached| {
                let guard = gateway_build_lock(cached);
                guard.lock_shared().unwrap();
                guard
            });
        #[cfg(all(target_os = "macos", feature = "staged-bearer-file"))]
        {
            let signature = Command::new("codesign")
                .arg("-dv")
                .arg(program)
                .output()
                .unwrap();
            let details = String::from_utf8(signature.stderr).unwrap();
            assert!(signature.status.success());
            assert!(
                details
                    .lines()
                    .any(|line| line == "TeamIdentifier=974QD84WVC")
            );
            let (bits, flags) = details
                .split_once("flags=0x")
                .unwrap()
                .1
                .split_once('(')
                .unwrap();
            assert_ne!(u64::from_str_radix(bits, 16).unwrap() & 0x10000, 0);
            assert!(
                flags
                    .split_once(')')
                    .unwrap()
                    .0
                    .split(',')
                    .any(|f| f.trim() == "runtime")
            );
        }
        let mut cmd = Command::new(program);
        cmd.args(arguments);
        for (key, _) in std::env::vars_os() {
            let upper = key.to_ascii_uppercase();
            if [
                "SSL_CERT_FILE",
                "SSL_CERT_DIR",
                "SSLKEYLOGFILE",
                "HTTP_PROXY",
                "HTTPS_PROXY",
                "ALL_PROXY",
            ]
            .iter()
            .any(|forbidden| upper == *forbidden)
            {
                cmd.env_remove(key);
            }
        }
        let mut child = cmd
            .envs(vars.iter().copied())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        drop(launch_guard);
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

    #[cfg(feature = "staged-authority")]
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

static STAGED_GATEWAY_BIN: OnceLock<PathBuf> = OnceLock::new();
static DEFAULT_GATEWAY_BIN: OnceLock<PathBuf> = OnceLock::new();

// Cargo serializes compilation but releases its lock before the signing runner.
// Use a stable sibling file since both Cargo and codesign replace the executable.
fn gateway_build_lock(program: &Path) -> File {
    let directory = program.parent().unwrap();
    std::fs::create_dir_all(directory).unwrap();
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(directory.join(".gateway-build.lock"))
        .unwrap()
}

pub fn fresh_gateway_program() -> PathBuf {
    gateway_program(cfg!(feature = "staged-authority"))
}

// Nextest isolates tests in separate processes. Each process prepares a given
// variant once. Neither build may replace the workspace runner's executable.
pub fn gateway_program(staged: bool) -> PathBuf {
    let variable = if staged {
        "AGENTSTUDIO_GATEWAY_STAGED_BIN"
    } else {
        "AGENTSTUDIO_GATEWAY_DEFAULT_BIN"
    };
    if let Some(path) = std::env::var_os(variable) {
        let program = PathBuf::from(path);
        assert!(
            program.is_file(),
            "{variable} must name an existing gateway binary"
        );
        return program;
    }
    let (cache, directory) = if staged {
        (&STAGED_GATEWAY_BIN, "e2e-gateway-staged")
    } else {
        (&DEFAULT_GATEWAY_BIN, "e2e-gateway-default")
    };
    cache
        .get_or_init(|| build_signed_gateway(directory, staged))
        .clone()
}

fn build_signed_gateway(directory: &str, staged: bool) -> PathBuf {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let target = workspace.join("target").join(directory);
    let program = target.join("debug/agentstudio-gateway");
    let build_guard = gateway_build_lock(&program);
    build_guard.lock().unwrap();
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(cargo);
    if std::env::var_os("CI").is_none() {
        command.arg("gc");
    }
    command
        .current_dir(&workspace)
        .args(["build", "--target-dir"])
        .arg(&target)
        .args([
            "--locked",
            "--quiet",
            "-p",
            "agentstudio-gateway",
            "--bin",
            "agentstudio-gateway",
        ]);
    if staged {
        command.args(["--features", "staged-bearer-file"]);
    }
    let built = command.status().unwrap();
    assert!(
        built.success(),
        "building agentstudio-gateway failed: {built:?}"
    );
    assert!(
        program.is_file(),
        "missing gateway at {}",
        program.display()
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

/// Only the test operator reads the daemon diagnostic and stages a synthetic pin.
#[cfg(feature = "staged-authority")]
pub fn diagnostic_key(
    dir: &Path,
    address: std::net::SocketAddr,
    generation: u64,
    central: &crate::central_ticket_fixture::Central,
) -> Vec<u8> {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("daemon-peer.pub.json");
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let info: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(info.as_object().unwrap().len(), 5);
    assert_eq!(info["address"], address.to_string());
    assert_eq!(info["serving_generation"], generation);
    assert_eq!(info["machine_id"], central.machine_text());
    assert_eq!(info["organization_id"], central.organization.to_string());
    for child in std::fs::read_dir(dir).unwrap() {
        let file = child.unwrap().path();
        assert!(!matches!(
            file.extension().and_then(|e| e.to_str()),
            Some("crt" | "key" | "pem")
        ));
    }
    let key = base64::engine::general_purpose::STANDARD
        .decode(info["public_key_base64"].as_str().unwrap())
        .unwrap();
    assert_eq!(key.len(), 1952);
    key
}
