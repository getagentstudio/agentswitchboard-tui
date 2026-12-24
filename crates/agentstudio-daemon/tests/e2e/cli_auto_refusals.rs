//! The compiled default binaries on a Mac with no config: each refusal comes before anything
//! is served, and a process at the broker's path that is not the signed Router learns nothing.
use crate::central_ticket_fixture::UTC_START_MS;
use crate::fixture_isolation::isolated_path;
use crate::signed_process::{RunningProcess, fresh_gateway_program};
use agentstudio_link_quiche::TokioLinkClock;
use std::path::Path;

const DAEMON: &str = "agentstudio-daemon";
const GATEWAY: &str = "agentstudio-gateway";

fn spawn(name: &'static str, arguments: &[&str]) -> RunningProcess {
    if name == GATEWAY {
        RunningProcess::spawn(name, &fresh_gateway_program(), arguments)
    } else {
        let program = Path::new(env!("CARGO_BIN_EXE_agentstudio-daemon"));
        RunningProcess::spawn(name, program, arguments)
    }
}

async fn assert_refused(mut process: RunningProcess, reason: &str) {
    let guard = TokioLinkClock::starting_now(UTC_START_MS);
    assert!(!process.exit_status(&guard).await.success());
    let seen = &process.seen;
    assert!(seen.iter().any(|line| line.contains(reason)), "{seen:?}");
    assert!(!seen.iter().any(|line| line.contains("-ready")), "{seen:?}");
}

#[tokio::test]
async fn a_command_line_no_launch_can_use_is_refused_before_anything_is_dialed() {
    let home = tempfile::tempdir().unwrap();
    isolated_path(home.path());
    let socket = home.path().join("gw.sock");
    let socket_text = socket.to_str().unwrap();
    let non_loopback = "non-loopback bind addresses are refused";
    for (name, arguments, reason) in [
        (DAEMON, vec!["--auto", "--bind", "0.0.0.0:0"], non_loopback),
        (DAEMON, vec!["--bind", "[::]:0"], non_loopback),
        (DAEMON, vec!["--auto", "--config", "/x"], "Usage:"),
        (GATEWAY, vec!["--socket", "gw.sock"], "must be absolute"),
        (
            GATEWAY,
            vec!["--auto", "--socket", socket_text, "--staged-uid-only"],
            "Usage:",
        ),
        (
            GATEWAY,
            vec!["--auto", "--socket", socket_text, "--remote-link", "/x"],
            "Usage:",
        ),
    ] {
        assert_refused(spawn(name, &arguments), reason).await;
    }
    assert!(!socket.exists());
}

/// Whoever holds the broker's path without the Router's signature is dropped unasked.
#[cfg(debug_assertions)]
#[tokio::test]
async fn both_binaries_refuse_an_unsigned_process_at_the_brokers_path() {
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::AsyncReadExt as _;

    let home = tempfile::Builder::new().tempdir_in("/tmp").unwrap();
    let root = home.path().canonicalize().unwrap();
    isolated_path(&root);
    std::fs::create_dir(root.join("broker")).unwrap();
    for directory in [root.clone(), root.join("broker")] {
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let path = root.join("broker/broker.sock");
    let impostor = tokio::net::UnixListener::bind(&path).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let socket = root.join("gw.sock");
    let root = root.to_str().unwrap();
    for (name, arguments) in [
        (DAEMON, vec!["--auto", "--router-root", root]),
        (
            GATEWAY,
            vec![
                "--auto",
                "--socket",
                socket.to_str().unwrap(),
                "--router-root",
                root,
            ],
        ),
    ] {
        let process = spawn(name, &arguments);
        let overheard = async {
            let (mut asker, _) = impostor.accept().await.unwrap();
            let mut heard = Vec::new();
            let _ = asker.read_to_end(&mut heard).await;
            heard
        };
        let refused = assert_refused(process, "the Router broker could not be reached");
        let (heard, ()) = tokio::join!(overheard, refused);
        assert_eq!(heard, b"", "{name}");
    }
    assert!(!socket.exists());
}
