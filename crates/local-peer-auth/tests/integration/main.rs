use local_peer_auth::{PeerPolicy, verify_executable_on_disk};

fn policy() -> PeerPolicy<'static> {
    PeerPolicy {
        identifier: "dev.shravansunder.test.integration",
        team_id: "974QD84WVC",
        allowed_cdhashes: None,
        require_hardened_runtime: true,
        require_empty_entitlements: true,
        allowed_entitlements: &[],
    }
}

#[test]
fn reject_nonregular_writable_and_symlink() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("copy");
    let link = dir.path().join("link");
    let exe = std::env::current_exe().unwrap();
    symlink(&exe, &link).unwrap();
    std::fs::copy(&exe, &file).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o775)).unwrap();
    for path in [dir.path(), &file, &link] {
        assert!(verify_executable_on_disk(path, &policy()).is_err());
    }
}

#[cfg(target_os = "macos")]
#[test]
fn signed_peer_matches_disk_and_pin() {
    use local_peer_auth::verify_connected_peer;
    use std::os::{
        fd::AsFd,
        unix::net::{UnixListener, UnixStream},
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s");
    let listener = UnixListener::bind(&path).unwrap();
    let _client = UnixStream::connect(&path).unwrap();
    let (peer, _) = listener.accept().unwrap();
    let exe = std::env::current_exe().unwrap();
    let mut expected = policy();
    let hash = verify_executable_on_disk(&exe, &expected).unwrap();
    expected.allowed_cdhashes = Some(std::slice::from_ref(&hash));
    let verified = verify_connected_peer(peer.as_fd(), &expected).unwrap();
    assert_eq!(verified.cdhash, hash);
    assert_eq!(verified.euid, verified.ruid);
    for bad in [
        PeerPolicy {
            allowed_cdhashes: Some(&[[0; 20]]),
            ..expected
        },
        PeerPolicy {
            identifier: "wrong",
            ..expected
        },
        PeerPolicy {
            team_id: "other",
            ..expected
        },
    ] {
        assert!(verify_connected_peer(peer.as_fd(), &bad).is_err());
        assert!(verify_executable_on_disk(&exe, &bad).is_err());
    }
}

#[cfg(target_os = "macos")]
#[test]
fn ad_hoc_peer_receives_no_bytes() {
    use std::{
        os::{fd::AsFd, unix::net::UnixListener},
        process::{Command, Stdio},
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s");
    let listener = UnixListener::bind(&path).unwrap();
    // Apple Silicon requires at least an ad-hoc signature to execute native code.
    let client = dir.path().join("nc");
    std::fs::copy("/usr/bin/nc", &client).unwrap();
    assert!(
        Command::new("codesign")
            .args([
                "--force",
                "--sign",
                "-",
                "--identifier",
                policy().identifier,
                "--options",
                "runtime"
            ])
            .arg(&client)
            .status()
            .unwrap()
            .success()
    );
    let mut child = Command::new(client)
        .arg("-U")
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let (peer, _) = listener.accept().unwrap();
    let result = local_peer_auth::verify_connected_peer(peer.as_fd(), &policy());
    drop(peer);
    child.stdin.take();
    let output = child.wait_with_output().unwrap();
    assert!(result.is_err());
    assert!(output.stdout.is_empty());
}
