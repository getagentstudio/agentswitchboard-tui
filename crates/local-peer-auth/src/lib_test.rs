use super::{adopt_fd3_socket, spawn_with_fd3};
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, UdpSocket};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::process::Command;

#[test]
fn take_env_var_returns_a_copy_and_always_removes_the_variable() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let token = "LOCAL_PEER_AUTH_TAKE_TOKEN";
    let empty = "LOCAL_PEER_AUTH_TAKE_EMPTY";
    let binary = "LOCAL_PEER_AUTH_TAKE_BINARY";
    // nextest gives each test its own process, and this test owns its only thread.
    #[expect(
        unsafe_code,
        reason = "single-threaded test process edits its own environment"
    )]
    unsafe {
        std::env::set_var(token, "resume-token-1");
        std::env::set_var(empty, "");
        std::env::set_var(binary, OsStr::from_bytes(&[0xff, 0xfe]));
    }
    assert_eq!(
        super::take_env_var(c"LOCAL_PEER_AUTH_TAKE_TOKEN").as_deref(),
        Some("resume-token-1")
    );
    assert_eq!(super::take_env_var(c"LOCAL_PEER_AUTH_TAKE_TOKEN"), None);
    assert_eq!(super::take_env_var(c"LOCAL_PEER_AUTH_TAKE_EMPTY"), None);
    assert_eq!(super::take_env_var(c"LOCAL_PEER_AUTH_TAKE_BINARY"), None);
    for name in [token, empty, binary] {
        assert!(std::env::var_os(name).is_none(), "{name} still set");
    }
    // A name the C library refuses to unset is never trusted.
    assert_eq!(super::take_env_var(c"LOCAL_PEER_AUTH=BAD"), None);
}

#[test]
fn inherited_descriptor_contract() {
    // Re-exec the same signed test in a fresh process for each single-use claim.
    const CASE: &str = "LOCAL_PEER_AUTH_FD3_CASE";
    if let Ok(case) = std::env::var(CASE) {
        let result = adopt_fd3_socket();
        if case == "stream" {
            let mut socket = result.unwrap();
            assert!(socket.as_raw_fd() >= 4);
            for fd in [3, socket.as_raw_fd()] {
                #[expect(unsafe_code, reason = "F_GETFD only inspects the descriptor flags")]
                let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
                assert!(flags >= 0 && flags & libc::FD_CLOEXEC != 0, "fd {fd}");
            }
            socket.write_all(b"ok").unwrap();
            assert_eq!(
                adopt_fd3_socket().unwrap_err().kind(),
                ErrorKind::AlreadyExists
            );
            assert_eq!(
                socket.read(&mut [0]).unwrap_err().kind(),
                ErrorKind::WouldBlock
            );
        } else {
            assert_eq!(
                result.unwrap_err().kind(),
                ErrorKind::InvalidInput,
                "{case}"
            );
            if case != "missing" {
                #[expect(
                    unsafe_code,
                    reason = "F_GETFD checks that rejection preserved the original"
                )]
                let flags = unsafe { libc::fcntl(3, libc::F_GETFD) };
                assert_eq!(flags, 0, "{case} must leave FD 3 open and unchanged");
            }
            assert_eq!(
                adopt_fd3_socket().unwrap_err().kind(),
                ErrorKind::AlreadyExists
            );
        }
        return;
    }
    let run = |case: &str, fd: Option<OwnedFd>| {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "tests::inherited_descriptor_contract",
                "--nocapture",
            ])
            .env(CASE, case);
        let mut child = if let Some(fd) = fd {
            spawn_with_fd3(&mut command, fd).unwrap()
        } else {
            use std::os::unix::process::CommandExt;
            #[expect(
                unsafe_code,
                reason = "close only the child slot using an async-signal-safe call before exec"
            )]
            unsafe {
                command.pre_exec(|| {
                    libc::close(3);
                    Ok(())
                });
            }
            command.spawn().unwrap()
        };
        drop(command);
        assert!(child.wait().unwrap().success(), "{case}");
    };
    run("missing", None);
    run("file", Some(tempfile::tempfile().unwrap().into()));
    run("pipe", Some(std::io::pipe().unwrap().0.into()));
    run(
        "tcp",
        Some(TcpListener::bind("127.0.0.1:0").unwrap().into()),
    );
    run("udp", Some(UdpSocket::bind("127.0.0.1:0").unwrap().into()));
    run("datagram", Some(UnixDatagram::unbound().unwrap().into()));
    let (mut peer, inherited) = UnixStream::pair().unwrap();
    run("stream", Some(inherited.into()));
    let mut bytes = [0; 2];
    peer.read_exact(&mut bytes).unwrap();
    assert_eq!(&bytes, b"ok");
}

#[cfg(target_os = "macos")]
mod suspended {
    use super::*;
    use crate::{
        PeerPolicy, VerifiedSpawn, macos_security::verify_pid, spawn_suspended,
        spawn_verified_with_fd3, verify_executable_on_disk,
    };
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    fn policy() -> PeerPolicy<'static> {
        PeerPolicy {
            identifier: "dev.shravansunder.test.probe",
            team_id: "974QD84WVC",
            require_empty_entitlements: true,
            require_hardened_runtime: true,
            allowed_cdhashes: None,
            allowed_entitlements: &[],
        }
    }
    fn signed(dir: &Path, name: &str, source: &str) -> PathBuf {
        let path = dir.join(name).join("probe");
        std::fs::create_dir(path.parent().unwrap()).unwrap();
        std::fs::copy(source, &path).unwrap();
        assert!(
            Command::new(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../scripts/tooling/cargo_debug_signing_runner.sh"
            ))
            .arg("--sign-only")
            .arg(&path)
            .status()
            .unwrap()
            .success()
        );
        path
    }
    fn argv(path: &Path, script: &str) -> [CString; 3] {
        [
            CString::new(path.as_os_str().as_bytes()).unwrap(),
            c"-c".to_owned(),
            CString::new(script).unwrap(),
        ]
    }
    fn spec(args: &[CString]) -> VerifiedSpawn<'_> {
        VerifiedSpawn {
            argv: args,
            environment: &[],
            cwd: c"/",
        }
    }
    fn assert_reaped(pid: i32) {
        #[expect(
            unsafe_code,
            reason = "query only this test's pid, ignoring exit status"
        )]
        let rc = unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) };
        assert_eq!(rc, -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD)
        );
    }
    #[test]
    fn rejects_auto_reap_before_attempting_spawn() {
        let args = argv(Path::new("/nonexistent"), "");
        for (handler, flags) in [(libc::SIG_IGN, 0), (libc::SIG_DFL, libc::SA_NOCLDWAIT)] {
            let (mut peer, child) = UnixStream::pair().unwrap();
            #[expect(
                unsafe_code,
                reason = "save and restore the isolated nextest process disposition"
            )]
            let result = unsafe {
                let mut old = std::mem::zeroed();
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = handler;
                action.sa_flags = flags;
                assert_eq!(libc::sigaction(libc::SIGCHLD, &action, &mut old), 0);
                let result = spawn_verified_with_fd3(&spec(&args), child.into(), &policy());
                assert_eq!(
                    libc::sigaction(libc::SIGCHLD, &old, std::ptr::null_mut()),
                    0
                );
                result
            };
            let err = result
                .err()
                .expect("auto-reap must fail before looking up the path");
            assert_eq!(err.kind(), ErrorKind::PermissionDenied);
            assert!(err.to_string().contains("SIGCHLD"));
            assert_eq!(peer.read(&mut [0]).unwrap(), 0);
        }
    }
    #[test]
    fn early_child_death_does_not_resume_or_leave_a_zombie() {
        let dir = tempfile::tempdir().unwrap();
        let file = signed(dir.path(), "early", "/bin/bash");
        let args = argv(&file, "printf started >&3");
        let (mut peer, fd) = UnixStream::pair().unwrap();
        let child = spawn_suspended(&spec(&args), fd.as_raw_fd()).unwrap();
        let pid = child.pid;
        drop(fd);
        child.kill().unwrap();
        #[expect(
            unsafe_code,
            reason = "observe termination without taking the child's wait status"
        )]
        unsafe {
            let mut info = std::mem::zeroed();
            assert_eq!(
                libc::waitid(
                    libc::P_PID,
                    pid.try_into().unwrap(),
                    &mut info,
                    libc::WEXITED | libc::WNOWAIT
                ),
                0
            );
        }
        assert!(verify_pid(pid, &policy()).is_err());
        drop(child);
        assert_reaped(pid);
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
    }
    #[test]
    fn replacing_the_file_cannot_change_the_suspended_guests_identity() {
        let dir = tempfile::tempdir().unwrap();
        let wrong = signed(dir.path(), "other", "/bin/bash");
        let pinned = signed(dir.path(), "pinned", "/usr/bin/true");
        let expected = verify_executable_on_disk(&pinned, &policy()).unwrap();
        let other = verify_executable_on_disk(&wrong, &policy()).unwrap();
        assert_ne!(other, expected);
        let rule = PeerPolicy {
            allowed_cdhashes: Some(&[expected]),
            ..policy()
        };
        let args = argv(&wrong, "printf wrong >&3");
        let (mut peer, fd) = UnixStream::pair().unwrap();
        let child = spawn_suspended(&spec(&args), fd.as_raw_fd()).unwrap();
        let pid = child.pid;
        drop(fd);
        assert_eq!(verify_pid(pid, &policy()).unwrap(), other);
        std::fs::rename(pinned, &wrong).unwrap();
        assert_eq!(verify_executable_on_disk(&wrong, &rule).unwrap(), expected);
        assert!(matches!(
            verify_pid(pid, &rule),
            Err(crate::PeerAuthError::Rejected)
        ));
        drop(child);
        assert_reaped(pid);
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
    }
    #[test]
    fn concurrent_renames_never_resume_the_unpinned_image() {
        use std::sync::Barrier;
        let dir = tempfile::tempdir().unwrap();
        let target = signed(dir.path(), "target", "/usr/bin/true");
        let other = signed(dir.path(), "other", "/bin/bash");
        let pin = verify_executable_on_disk(&target, &policy()).unwrap();
        let rule = PeerPolicy {
            allowed_cdhashes: Some(&[pin]),
            ..policy()
        };
        let args = argv(&target, "printf wrong >&3");
        let other_path = CString::new(other.as_os_str().as_bytes()).unwrap();
        let mut resumed = 0;
        let mut refused = 0;
        for _ in 0..1000 {
            let (mut peer, fd) = UnixStream::pair().unwrap();
            let start = Barrier::new(2);
            let result = std::thread::scope(|scope| {
                scope.spawn(|| {
                    start.wait();
                    #[expect(unsafe_code, reason = "atomically exchange only these two test files")]
                    let rc = unsafe {
                        libc::renamex_np(args[0].as_ptr(), other_path.as_ptr(), libc::RENAME_SWAP)
                    };
                    assert_eq!(rc, 0);
                });
                start.wait();
                spawn_verified_with_fd3(&spec(&args), fd.into(), &rule)
            });
            match result {
                Ok(mut child) => {
                    assert!(child.wait_success().unwrap());
                    resumed += 1;
                }
                Err(err) => {
                    assert_eq!(err.kind(), ErrorKind::PermissionDenied);
                    refused += 1;
                }
            }
            assert_eq!(
                peer.read(&mut [0]).unwrap(),
                0,
                "unpinned shell wrote to FD 3"
            );
        }
        eprintln!("rename race: {resumed} resumed, {refused} refused");
        assert_eq!(resumed + refused, 1000);
        assert!(refused > 0);
    }
    #[test]
    fn wrong_pin_or_identifier_never_runs_the_child() {
        let dir = tempfile::tempdir().unwrap();
        let file = signed(dir.path(), "wrong", "/bin/bash");
        let args = argv(&file, "printf wrong >&3");
        for rule in [
            PeerPolicy {
                identifier: "wrong",
                ..policy()
            },
            PeerPolicy {
                allowed_cdhashes: Some(&[[0; 20]]),
                ..policy()
            },
        ] {
            let (mut peer, fd) = UnixStream::pair().unwrap();
            let err = spawn_verified_with_fd3(&spec(&args), fd.into(), &rule)
                .err()
                .unwrap();
            assert_eq!(err.kind(), ErrorKind::PermissionDenied);
            assert_eq!(peer.read(&mut [0]).unwrap(), 0);
        }
    }
    #[test]
    fn signed_shell_receives_only_stdio_and_fd3_with_reset_signals() {
        let dir = tempfile::tempdir().unwrap();
        let file = signed(dir.path(), "shell", "/bin/bash");
        let expected = verify_executable_on_disk(&file, &policy()).unwrap();
        let rule = PeerPolicy {
            allowed_cdhashes: Some(&[expected]),
            ..policy()
        };
        // The test harness can already own FD 3. Hand it to a separate signed
        // instance explicitly instead of assuming the first descriptor is free.
        const REEXEC: &str = "AGSTUI_TEST_FD3_HANDOFF";
        if std::env::var_os(REEXEC).is_none() {
            let (mut peer, fd) = UnixStream::pair().unwrap();
            let mut cmd = Command::new(std::env::current_exe().unwrap());
            cmd.env(REEXEC, "1").args([
                "--exact",
                "tests::suspended::signed_shell_receives_only_stdio_and_fd3_with_reset_signals",
            ]);
            let mut child = spawn_with_fd3(&mut cmd, fd.into()).unwrap();
            drop(cmd);
            assert!(child.wait().unwrap().success());
            let mut received = Vec::new();
            peer.read_to_end(&mut received).unwrap();
            assert_eq!(received, b"ready");
            return;
        }
        use std::os::fd::FromRawFd;
        #[expect(
            unsafe_code,
            reason = "the parent passed FD 3 exclusively to this re-exec"
        )]
        let inherited = unsafe {
            assert_eq!(libc::fcntl(3, libc::F_SETFD, libc::FD_CLOEXEC), 0);
            UnixStream::from_raw_fd(3)
        };
        let (peer, other) = UnixStream::pair().unwrap();
        assert!(other.as_raw_fd() > 3);
        let sentinel = std::fs::File::open("/dev/null").unwrap();
        #[expect(
            unsafe_code,
            reason = "F_DUPFD makes a fresh, non-CLOEXEC descriptor above shell scratch slots"
        )]
        let sentinel = unsafe {
            let n = libc::fcntl(sentinel.as_raw_fd(), libc::F_DUPFD, 80);
            assert!(n >= 80);
            OwnedFd::from_raw_fd(n)
        };
        let leak = sentinel.as_raw_fd();
        for (peer, fd) in [(None, inherited), (Some(peer), other)] {
            let script = format!(
                "test \"$PWD\" = / && test ! -e /dev/fd/{leak} && test -e /dev/fd/0 && test -e /dev/fd/1 && test -e /dev/fd/2 && printf ready >&3; kill -PIPE $$; printf survived >&3"
            );
            let args = argv(&file, &script);
            #[expect(
                unsafe_code,
                reason = "block SIGPIPE on this test thread only and restore its mask"
            )]
            let mut child = unsafe {
                let mask = 1 << (libc::SIGPIPE - 1);
                let mut old = 0;
                assert_eq!(libc::pthread_sigmask(libc::SIG_BLOCK, &mask, &mut old), 0);
                let result = spawn_verified_with_fd3(&spec(&args), fd.into(), &rule);
                assert_eq!(
                    libc::pthread_sigmask(libc::SIG_SETMASK, &old, std::ptr::null_mut()),
                    0
                );
                result.unwrap()
            };
            if let Some(mut peer) = peer {
                let mut bytes = Vec::new();
                peer.read_to_end(&mut bytes).unwrap();
                assert_eq!(bytes, b"ready");
            }
            assert!(!child.wait_success().unwrap());
            assert!(child.try_exited().unwrap());
            assert_reaped(child.pid);
        }
    }
}
