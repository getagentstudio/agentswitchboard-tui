use super::{adopt_fd3_socket, spawn_with_fd3};
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, UdpSocket};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::process::Command;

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
