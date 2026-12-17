//! Launch and collect the signed CLI fixtures with bounded waits.
use crate::live_link_scene::OUTCOME_LIMIT;
use agentstudio_gateway::remote::remote_cli_config::PeerRecordConfig;
use agentstudio_link_core::PeerIdentityRecord;
use agentstudio_link_quiche::{LinkClock, TokioLinkClock};
use base64::Engine as _;
use rustix::process::{Pid, Signal, kill_process};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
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
        let mut child = Command::new(program)
            .args(arguments)
            .env_remove("SSL_CERT_DIR")
            .env_remove("SSL_CERT_FILE")
            .env_remove("SSLKEYLOGFILE")
            .env_remove("HTTP_PROXY")
            .env_remove("HTTPS_PROXY")
            .env_remove("ALL_PROXY")
            .envs(vars.iter().copied())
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
