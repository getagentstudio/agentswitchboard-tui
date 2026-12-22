#![cfg(test)]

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
            team_id: "0000000000",
            ..expected
        },
    ] {
        assert!(verify_connected_peer(peer.as_fd(), &bad).is_err());
        assert!(verify_executable_on_disk(&exe, &bad).is_err());
    }
}

#[cfg(target_os = "macos")]
#[test]
fn verified_child_starts_with_empty_signal_mask_and_no_sentinel() {
    use local_peer_auth::{VerifiedSpawn, spawn_verified_with_fd3};
    use std::{
        ffi::CString,
        os::{
            fd::{AsRawFd, FromRawFd, OwnedFd},
            unix::{ffi::OsStrExt, net::UnixStream},
        },
    };
    const SENTINEL: &str = "CHECK_CLOSED_FD";
    if let Ok(number) = std::env::var(SENTINEL) {
        let fd = number.parse::<i32>().unwrap();
        #[expect(
            unsafe_code,
            reason = "read-only checks of the test child's mask and descriptors"
        )]
        unsafe {
            assert_eq!(libc::fcntl(fd, libc::F_GETFD), -1);
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::EBADF)
            );
            for inherited in 0..=3 {
                assert!(libc::fcntl(inherited, libc::F_GETFD) >= 0);
            }
            let mut mask = 0;
            assert_eq!(
                libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), &mut mask),
                0
            );
            assert_eq!(mask, 0);
        }
        assert_eq!(std::env::current_dir().unwrap(), std::path::Path::new("/"));
        std::io::Write::write_all(
            &mut local_peer_auth::adopt_fd3_socket().unwrap(),
            b"verified",
        )
        .unwrap();
        return;
    }
    let exe = std::env::current_exe().unwrap();
    let argv = [
        CString::new(exe.as_os_str().as_bytes()).unwrap(),
        c"--exact".to_owned(),
        c"verified_child_starts_with_empty_signal_mask_and_no_sentinel".to_owned(),
    ];
    let (mut peer, child_fd) = UnixStream::pair().unwrap();
    #[expect(
        unsafe_code,
        reason = "own a dedicated high descriptor without CLOEXEC"
    )]
    let sentinel = unsafe {
        let raw = libc::fcntl(peer.as_raw_fd(), libc::F_DUPFD, 80);
        assert!(raw >= 80);
        OwnedFd::from_raw_fd(raw)
    };
    let environment = [CString::new(format!("{SENTINEL}={}", sentinel.as_raw_fd())).unwrap()];
    let spec = VerifiedSpawn {
        argv: &argv,
        environment: &environment,
        cwd: c"/",
    };
    #[expect(
        unsafe_code,
        reason = "block a signal on this thread for the spawn and restore its mask"
    )]
    let mut process = unsafe {
        let mut previous = 0;
        let mask = 1 << (libc::SIGUSR1 - 1);
        assert_eq!(
            libc::pthread_sigmask(libc::SIG_BLOCK, &mask, &mut previous),
            0
        );
        let result = spawn_verified_with_fd3(&spec, child_fd.into(), &policy());
        assert_eq!(
            libc::pthread_sigmask(libc::SIG_SETMASK, &previous, std::ptr::null_mut()),
            0
        );
        result.unwrap()
    };
    assert!(process.wait_success().unwrap());
    let mut received = Vec::new();
    std::io::Read::read_to_end(&mut peer, &mut received).unwrap();
    assert_eq!(received, b"verified");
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

#[cfg(target_os = "macos")]
#[test]
fn unlisted_entitlement_refused_on_disk_and_live() {
    check_entitlement("com.apple.security.network.client", true);
    check_entitlement("com.apple.security.get-task-allow", false);
}
#[cfg(target_os = "macos")]
fn check_entitlement(entitlement: &str, live_allowed: bool) {
    use local_peer_auth::{PeerAuthError, verify_connected_peer};
    use std::{
        os::{fd::AsFd, unix::net::UnixListener},
        process::{Command, Stdio},
    };
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("s");
    let listener = UnixListener::bind(&socket).unwrap();
    let identities = Command::new("security")
        .args(["find-identity", "-v", "-p", "codesigning"])
        .output()
        .unwrap();
    assert!(identities.status.success());
    let listing = String::from_utf8(identities.stdout).unwrap();
    let identity = listing
        .lines()
        .find(|line| line.contains("Developer ID Application:") && line.contains(policy().team_id))
        .and_then(|line| line.split_whitespace().nth(1))
        .expect("Developer ID for signed fixture");
    let client = dir.path().join("peer");
    let plist = dir.path().join("peer.plist");
    std::fs::write(
        &plist,
        format!("<plist version=\"1.0\"><dict><key>{entitlement}</key><true/></dict></plist>"),
    )
    .unwrap();
    std::fs::copy("/usr/bin/nc", &client).unwrap();
    assert!(
        Command::new("codesign")
            .args([
                "--force",
                "--timestamp=none",
                "--sign",
                identity,
                "--identifier",
                policy().identifier,
                "--options",
                "runtime",
                "--entitlements"
            ])
            .arg(&plist)
            .arg(&client)
            .status()
            .unwrap()
            .success()
    );
    let permitted = PeerPolicy {
        require_empty_entitlements: false,
        allowed_entitlements: &[entitlement],
        ..policy()
    };
    let hash = verify_executable_on_disk(&client, &permitted).unwrap();
    let (mut peer, child_fd) = std::os::unix::net::UnixStream::pair().unwrap();
    use std::os::unix::ffi::OsStrExt;
    let argv = [std::ffi::CString::new(client.as_os_str().as_bytes()).unwrap()];
    let spec = local_peer_auth::VerifiedSpawn {
        argv: &argv,
        environment: &[],
        cwd: c"/",
    };
    let rejected = local_peer_auth::spawn_verified_with_fd3(&spec, child_fd.into(), &policy())
        .err()
        .unwrap();
    assert_eq!(rejected.kind(), std::io::ErrorKind::PermissionDenied);
    assert_eq!(std::io::Read::read(&mut peer, &mut [0]).unwrap(), 0);
    let mut child = Command::new(&client)
        .arg("-U")
        .arg(&socket)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let (peer, _) = listener.accept().unwrap();
    let live = verify_connected_peer(peer.as_fd(), &permitted);
    let results = [
        policy(),
        PeerPolicy {
            allowed_entitlements: &["com.apple.security.cs.allow-jit"],
            ..permitted
        },
    ]
    .map(|rule| {
        (
            verify_executable_on_disk(&client, &rule),
            verify_connected_peer(peer.as_fd(), &rule),
        )
    });
    drop(peer);
    child.stdin.take();
    let output = child.wait_with_output().unwrap();
    assert!(output.stdout.is_empty());
    if live_allowed {
        assert_eq!(live.unwrap().cdhash, hash);
    } else {
        // A plist allowance cannot authorize a forbidden live status bit.
        assert!(matches!(live, Err(PeerAuthError::Rejected)));
    }
    for (disk, connection) in results {
        assert!(matches!(disk, Err(PeerAuthError::Rejected)));
        assert!(matches!(connection, Err(PeerAuthError::Rejected)));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn same_uid_is_insufficient_without_code_identity() {
    use std::os::{fd::AsFd, unix::net::UnixStream};
    let (peer, _other) = UnixStream::pair().unwrap();
    assert!(matches!(
        local_peer_auth::verify_connected_peer(peer.as_fd(), &policy()),
        Err(local_peer_auth::PeerAuthError::UnsupportedPlatform)
    ));
}
