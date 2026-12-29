use super::{run_byte_relay, verify_gateway};
impl crate::child_exec::UiProcess for std::process::Child {
    fn try_exited(&mut self) -> io::Result<bool> {
        Ok(self.try_wait()?.is_some())
    }
    fn kill(&mut self) -> io::Result<()> {
        self.kill()
    }
    fn wait_success(&mut self) -> io::Result<bool> {
        Ok(self.wait()?.success())
    }
}
mod histories {
    include!("../tests/byte_relay_hegel.rs");
}
use std::{
    io::{self, Read, Write},
    os::{
        fd::OwnedFd,
        unix::net::{UnixListener, UnixStream},
    },
    thread,
};
fn frame(id: u32, op: u8, bytes: &[u8]) -> Vec<u8> {
    let mut data = id.to_le_bytes().to_vec();
    data.push(op);
    data.extend(u32::try_from(bytes.len()).unwrap().to_le_bytes());
    data.extend(bytes);
    data
}
fn read_expected(socket: &mut UnixStream, expected: &[u8]) {
    let mut data = vec![0; expected.len()];
    socket.read_exact(&mut data).unwrap();
    assert_eq!(data, expected);
}

#[test]
fn ui_read_retries_transient_errors_without_treating_them_as_eof() {
    struct FirstError(Option<io::ErrorKind>);
    impl Read for FirstError {
        fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
            if let Some(kind) = self.0.take() {
                return Err(kind.into());
            }
            b"x".as_slice().read(dst)
        }
    }
    let mut byte = [0];
    for kind in [io::ErrorKind::Interrupted, io::ErrorKind::WouldBlock] {
        let mut source = FirstError(Some(kind));
        assert_eq!(super::read_ui_frame(&mut source, &mut byte).unwrap(), None);
        assert_eq!(
            super::read_ui_frame(&mut source, &mut byte).unwrap(),
            Some(1)
        );
        assert_eq!(byte, *b"x");
    }
    assert_eq!(
        super::read_ui_frame(&mut io::empty(), &mut byte).unwrap(),
        Some(0)
    );
    let mut failed = FirstError(Some(io::ErrorKind::BrokenPipe));
    assert_eq!(
        super::read_ui_frame(&mut failed, &mut byte)
            .unwrap_err()
            .kind(),
        io::ErrorKind::BrokenPipe
    );
}
fn exchange(input: Vec<u8>, mut connect: impl FnMut() -> io::Result<OwnedFd>) -> io::Result<()> {
    let (mut ui, parent) = UnixStream::pair()?;
    ui.write_all(&input)?;
    ui.shutdown(std::net::Shutdown::Write)?;
    run_byte_relay(
        parent,
        &mut connect,
        || std::time::Duration::ZERO,
        || Ok(false),
    )
}
#[test]
fn malformed_headers_fail_before_connect() {
    for op in 0..=255 {
        if op == 1 {
            continue;
        }
        assert!(exchange(frame(9, op, &[]), || panic!("unexpected open")).is_err());
    }
    for data in [
        frame(2, 1, b"x"),
        vec![1, 0, 0, 0, 2, 1, 64, 0, 0],
        vec![3; 8],
    ] {
        assert!(exchange(data, || panic!("unexpected open")).is_err());
    }
}
#[test]
fn reject_duplicate_open_and_invalid_half_close() {
    for tail in [
        frame(1, 1, &[]),
        vec![1, 0, 0, 0, 2, 1, 64, 0, 0],
        frame(1, 3, b"x"),
        frame(1, 4, b"x"),
        [frame(1, 3, &[]), frame(1, 2, b"x")].concat(),
        [frame(1, 3, &[]), frame(1, 3, &[])].concat(),
    ] {
        let (gateway, connection) = UnixStream::pair().unwrap();
        let mut socket = Some(connection);
        assert!(
            exchange([frame(1, 1, &[]), tail].concat(), || Ok(socket
                .take()
                .unwrap()
                .into()))
            .is_err()
        );
        drop(gateway);
    }
}
#[test]
fn full_chunk_half_close_eof_and_reset() {
    let (mut ui, parent) = UnixStream::pair().unwrap();
    let (mut gateway, up) = UnixStream::pair().unwrap();
    let (mut reset, other) = UnixStream::pair().unwrap();
    let worker = thread::spawn(move || {
        let mut sockets = [up, other].into_iter();
        run_byte_relay(
            parent,
            || Ok(sockets.next().unwrap().into()),
            || std::time::Duration::ZERO,
            || Ok(false),
        )
    });
    let id = 0x12345678;
    let chunk = vec![0x42; 16384];
    ui.write_all(&frame(id, 1, &[])).unwrap();
    ui.write_all(&frame(id, 2, &chunk)).unwrap();
    ui.write_all(&frame(id, 3, &[])).unwrap();
    let mut bytes = Vec::new();
    gateway.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, chunk);
    gateway.write_all(b"ok").unwrap();
    drop(gateway);
    read_expected(&mut ui, &frame(id, 2, b"ok"));
    read_expected(&mut ui, &frame(id, 3, &[]));
    ui.write_all(&frame(id, 2, b"late")).unwrap();
    ui.write_all(&frame(id, 3, &[])).unwrap();
    ui.write_all(&frame(id, 4, &[])).unwrap();
    let id = id + 1;
    ui.write_all(&frame(id, 1, &[])).unwrap();
    ui.write_all(&frame(id, 2, b"next")).unwrap();
    read_expected(&mut reset, b"next");
    ui.write_all(&frame(id, 4, &[])).unwrap();
    assert_eq!(reset.read(&mut [0]).unwrap(), 0);
    drop(ui);
    worker.join().unwrap().unwrap();
}
#[test]
fn ninth_open_kills_child_and_closes_eight_sockets() {
    use std::process::{Command, Stdio};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s");
    let listener = UnixListener::bind(&path).unwrap();
    let (mut ui, parent) = UnixStream::pair().unwrap();
    let mut child = Command::new("/bin/cat")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();
    // Keep stdin live so Child::wait cannot end cat simply by closing its input.
    let mut keep_alive = child.stdin.take();
    let mut peers = Vec::new();
    for id in 1..=8 {
        ui.write_all(&frame(id, 1, &[])).unwrap();
    }
    for id in (1u32..=8).rev() {
        ui.write_all(&frame(id, 2, &id.to_le_bytes())).unwrap();
    }
    ui.write_all(&frame(9, 1, &[])).unwrap();
    ui.shutdown(std::net::Shutdown::Write).unwrap();
    let result = crate::child_exec::supervise(
        child,
        parent,
        || {
            let sock = UnixStream::connect(&path)?;
            peers.push(listener.accept()?.0);
            // If the limit regresses, let cat exit when the supervisor sees clean EOF.
            if peers.len() == 9 {
                drop(keep_alive.take());
            }
            Ok(sock.into())
        },
        || std::time::Duration::ZERO,
    );
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
    assert_eq!(peers.len(), 8);
    for (id, mut peer) in (1u32..=8).zip(peers) {
        read_expected(&mut peer, &id.to_le_bytes());
        assert_eq!(peer.read(&mut [0]).unwrap(), 0)
    }
    assert!(
        !Command::new("/bin/kill")
            .args(["-0", &pid.to_string()])
            .status()
            .unwrap()
            .success()
    );
}
#[test]
fn unverified_open_cannot_forward_queued_data() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s");
    let listener = UnixListener::bind(&path).unwrap();
    let result = exchange(
        [frame(1, 1, &[]), frame(1, 2, b"must stay private")].concat(),
        || verify_gateway(UnixStream::connect(&path)?.into()),
    );
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    let (mut peer, _) = listener.accept().unwrap();
    assert_eq!(peer.read(&mut [0]).unwrap(), 0);
}

fn send_request(ui: &mut UnixStream, id: u32, method: &str, body: &str) {
    let request = format!(
        "{method} /mcp HTTP/1.1\r\nHost: gateway\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    ui.write_all(&frame(id, 1, &[])).unwrap();
    ui.write_all(&frame(id, 2, request.as_bytes())).unwrap();
}

fn read_reply(ui: &mut UnixStream, id: u32, expected: &str, crossed_eof: &mut Option<u32>) {
    let mut reply = Vec::new();
    loop {
        let mut header = [0; 9];
        ui.read_exact(&mut header).unwrap();
        let [a, b, c, d, op, e, f, g, h] = header;
        let stream = u32::from_le_bytes([a, b, c, d]);
        let size = usize::try_from(u32::from_le_bytes([e, f, g, h])).unwrap();
        if Some(stream) == *crossed_eof {
            assert_eq!((op, size), (3, 0));
            *crossed_eof = None;
            continue;
        }
        assert_eq!(stream, id);
        if op == 3 {
            assert_eq!(size, 0);
            assert_ne!(id, 3, "observation ended before the concurrent page");
            break;
        }
        assert_eq!(op, 2);
        assert!((1..=16384).contains(&size));
        let mut bytes = vec![0; size];
        ui.read_exact(&mut bytes).unwrap();
        reply.extend(bytes);
        if id == 3 && reply.ends_with(b"\n\n") {
            break;
        }
    }
    assert_eq!(reply, format!("HTTP/1.1 200 OK\r\n{expected}").as_bytes());
}

fn run_inherited_client() {
    let mut ui = local_peer_auth::adopt_fd3_socket().unwrap();
    assert!(
        rustix::io::fcntl_getfd(&ui)
            .unwrap()
            .contains(rustix::io::FdFlags::CLOEXEC)
    );
    ui.set_nonblocking(false).unwrap();
    send_request(&mut ui, 1, "GET", "");
    read_reply(&mut ui, 1, "Connection: close\r\n\r\nfirst", &mut None);
    for bytes in [
        frame(1, 4, b""),
        frame(1, 2, b"late payload"),
        frame(1, 3, b""),
    ] {
        ui.write_all(&bytes).unwrap();
    }
    send_request(&mut ui, 2, "POST", "second");
    read_reply(
        &mut ui,
        2,
        "Transfer-Encoding: chunked\r\n\r\n2\r\nok\r\n0\r\n\r\n",
        &mut None,
    );
    send_request(&mut ui, 3, "GET", "");
    read_reply(
        &mut ui,
        3,
        "Content-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: live\n\n",
        &mut None,
    );
    send_request(&mut ui, 4, "POST", "while-live");
    let mut crossing = Some(3);
    read_reply(&mut ui, 4, "Content-Length: 4\r\n\r\npage", &mut crossing);
    if crossing.is_some() {
        read_expected(&mut ui, &frame(3, 3, &[]));
    }
    send_request(&mut ui, 5, "POST", "complete");
    read_reply(&mut ui, 5, "Content-Length: 4\r\n\r\ndone", &mut None);
    // DATA for a future ID is invalid. A larger OPEN would be legal.
    ui.write_all(&frame(7, 2, b"never opened")).unwrap();
    loop {
        thread::park();
    }
}

#[test]
fn rust_fd3_client_survives_crossed_frames_then_rejects_future_id() {
    use std::io::BufRead;
    use std::process::Command;
    use std::sync::mpsc;

    const CHILD: &str = "AGSTUI_CROSSED_FRAME_CHILD";
    if std::env::var_os(CHILD).is_some() {
        return run_inherited_client();
    }
    let (parent, child) = UnixStream::pair().unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.env(CHILD, "1").args([
        "--exact",
        "byte_relay::tests::rust_fd3_client_survives_crossed_frames_then_rejects_future_id",
    ]);
    let process = local_peer_auth::spawn_with_fd3(&mut command, child.into()).unwrap();
    let pid = process.id();
    drop(command);
    let (send, receive) = mpsc::channel::<UnixStream>();
    let server = thread::spawn(move || {
        let mut observation = None;
        for (method, body, response) in [
            ("GET", "", "Connection: close\r\n\r\nfirst"),
            (
                "POST",
                "second",
                "Transfer-Encoding: chunked\r\n\r\n2\r\nok\r\n0\r\n\r\n",
            ),
            (
                "GET",
                "",
                "Content-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: live\n\n",
            ),
            ("POST", "while-live", "Content-Length: 4\r\n\r\npage"),
            ("POST", "complete", "Content-Length: 4\r\n\r\ndone"),
        ] {
            let mut peer = receive.recv().unwrap();
            let mut request = io::BufReader::new(&peer);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert_ne!(request.read_line(&mut headers).unwrap(), 0);
            }
            assert!(headers.starts_with(&format!("{method} /mcp HTTP/1.1\r\n")));
            assert!(headers.contains(&format!("Content-Length: {}\r\n", body.len())));
            let mut payload = vec![0; body.len()];
            request.read_exact(&mut payload).unwrap();
            assert_eq!(payload, body.as_bytes());
            write!(peer, "HTTP/1.1 200 OK\r\n{response}").unwrap();
            if response.starts_with("Content-Type") {
                observation = Some(peer);
            } else if body == "while-live" {
                drop(observation.take().unwrap());
            }
        }
    });
    let result = crate::child_exec::supervise(
        process,
        parent,
        move || {
            let (local, upstream) = UnixStream::pair()?;
            send.send(upstream).map_err(io::Error::other)?;
            Ok(local.into())
        },
        || std::time::Duration::ZERO,
    );
    server.join().unwrap();
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
    assert!(
        !Command::new("/bin/kill")
            .args(["-0", &pid.to_string()])
            .status()
            .unwrap()
            .success()
    );
}

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};
const WATCHDOG: Duration = Duration::from_secs(5);

fn expect_isolated_reset(first: io::Result<OwnedFd>, trigger: Vec<u8>) {
    let (mut ui, parent) = UnixStream::pair().unwrap();
    let (mut peer, good) = UnixStream::pair().unwrap();
    ui.set_read_timeout(Some(WATCHDOG)).unwrap();
    peer.set_read_timeout(Some(WATCHDOG)).unwrap();
    let worker = thread::spawn(move || {
        let mut sockets = [first, Ok(good.into())].into_iter();
        run_byte_relay(
            parent,
            || sockets.next().unwrap(),
            || Duration::ZERO,
            || Ok(false),
        )
    });
    ui.write_all(&[frame(1, 1, &[]), frame(2, 1, &[]), trigger].concat())
        .unwrap();
    read_expected(&mut ui, &frame(1, 4, &[]));
    ui.write_all(&frame(1, 2, b"late")).unwrap();
    ui.write_all(&frame(2, 2, b"healthy")).unwrap();
    read_expected(&mut peer, b"healthy");
    peer.write_all(b"ok").unwrap();
    read_expected(&mut ui, &frame(2, 2, b"ok"));
    drop(peer);
    read_expected(&mut ui, &frame(2, 3, &[]));
    drop(ui);
    worker.join().unwrap().unwrap();
}

#[test]
fn connection_refusal_resets_only_the_failed_stream() {
    expect_isolated_reset(Err(io::ErrorKind::ConnectionRefused.into()), vec![]);
}

#[test]
fn upstream_write_failure_resets_only_the_failed_stream() {
    let (socket, _peer) = UnixStream::pair().unwrap();
    socket.shutdown(std::net::Shutdown::Write).unwrap();
    expect_isolated_reset(Ok(socket.into()), frame(1, 2, b"broken"));
}

#[test]
fn upstream_read_reset_keeps_the_other_stream_alive() {
    // TCP's abortive close deterministically produces a read error rather than Unix EOF.
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let socket = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (peer, _) = listener.accept().unwrap();
    rustix::net::sockopt::set_socket_linger(&peer, Some(Duration::ZERO)).unwrap();
    drop(peer);
    expect_isolated_reset(Ok(socket.into()), vec![]);
}

#[test]
fn upstream_shutdown_failure_resets_only_the_failed_stream() {
    // A pipe read end with an open write end stays quiet under poll(POLLIN) and fails
    // shutdown(SHUT_WR) with ENOTSOCK on both Linux and macOS.
    let (read_end, write_end) = io::pipe().unwrap();
    expect_isolated_reset(Ok(read_end.into()), frame(1, 3, &[]));
    drop(write_end);
}

fn close_with_blocked_writer(queue_reply: bool) {
    let (mut ui, parent) = UnixStream::pair().unwrap();
    let (mut upstream, mut drain) = UnixStream::pair().unwrap();
    let (second, mut reply) = UnixStream::pair().unwrap();
    upstream.set_nonblocking(true).unwrap();
    let mut filled = 0;
    loop {
        match upstream.write(&[0; 16384]) {
            Ok(0) => panic!("empty write"),
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) => panic!("{e}"),
        }
    }
    ui.write_all(&[frame(1, 1, &[]), frame(2, 1, &[]), frame(1, 2, b"payload")].concat())
        .unwrap();
    drop(ui);
    let (signal, ready) = mpsc::channel();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let worker = thread::spawn(move || {
        let mut sockets = [upstream, second].into_iter();
        run_byte_relay(
            parent,
            || Ok(sockets.next().unwrap().into()),
            || Duration::ZERO,
            || {
                let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
                if n == 2 {
                    signal.send(()).unwrap();
                }
                if n >= 64 {
                    return Err(io::Error::other("spin"));
                }
                Ok(false)
            },
        )
    });
    ready.recv_timeout(WATCHDOG).unwrap();
    if queue_reply {
        // Only the second socket can make progress. Its reply queues output
        // before the relay polls the closed UI for writability.
        reply.write_all(b"reply").unwrap();
        assert_eq!(
            worker.join().unwrap().unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
    } else {
        drain.set_read_timeout(Some(WATCHDOG)).unwrap();
        let mut bytes = Vec::new();
        drain.read_to_end(&mut bytes).unwrap();
        worker.join().unwrap().unwrap();
        assert_eq!(&bytes[filled..], b"payload");
    }
    assert!(calls.load(Ordering::SeqCst) < 64);
}

#[test]
fn closed_ui_does_not_spin_while_only_upstream_is_writable() {
    // Case A guards POSIX/Linux polling where POLLHUP can arrive with no
    // requested events. On Darwin the unconditional UI poll mutant also passed.
    close_with_blocked_writer(false);
}

#[test]
fn closed_ui_with_queued_output_reports_broken_pipe_without_spinning() {
    // Case B exercises Darwin's POLLHUP without POLLOUT. The POLLOUT-only
    // mutant hit the spin tripwire instead of returning BrokenPipe.
    close_with_blocked_writer(true);
}

#[test]
fn gateway_directory_allows_shared_agentstudio_but_keeps_tui_and_socket_private() {
    use std::{fs, os::unix::fs::PermissionsExt, os::unix::fs::symlink, path::Path};
    let home = tempfile::tempdir().unwrap();
    let studio = home.path().join(".agentstudio");
    let tui = studio.join("tui");
    fs::create_dir_all(&tui).unwrap();
    let socket = tui.join("gateway.sock");
    // Bind under the short name first. A long temporary root can leave
    // too few bytes for the full gateway pathname in sockaddr_un.
    let short = home.path().join("s");
    let _listener = UnixListener::bind(&short).unwrap();
    fs::rename(short, &socket).unwrap();
    let chmod = |path: &Path, mode| fs::set_permissions(path, fs::Permissions::from_mode(mode));
    let opens = || super::open_gateway_directory(home.path()).is_ok();
    for (studio_mode, tui_mode, socket_mode, accepted) in [
        (0o755, 0o700, 0o600, true),
        (0o700, 0o700, 0o600, true),
        (0o777, 0o700, 0o600, false),
        (0o775, 0o700, 0o600, false),
        (0o757, 0o700, 0o600, false),
        (0o755, 0o755, 0o600, false),
        (0o755, 0o710, 0o600, false),
        (0o755, 0o700, 0o660, false),
        (0o755, 0o700, 0o604, false),
    ] {
        chmod(&studio, studio_mode).unwrap();
        chmod(&tui, tui_mode).unwrap();
        chmod(&socket, socket_mode).unwrap();
        let modes = format!("{studio_mode:o}/{tui_mode:o}/{socket_mode:o}");
        assert_eq!(opens(), accepted, "{modes}");
    }
    chmod(&socket, 0o600).unwrap();
    fs::rename(&tui, studio.join("real-tui")).unwrap();
    symlink(studio.join("real-tui"), &tui).unwrap();
    assert!(!opens(), "symlinked tui directory");
    fs::remove_file(&tui).unwrap();
    fs::rename(studio.join("real-tui"), &tui).unwrap();
    assert!(opens());
    fs::remove_file(&socket).unwrap();
    fs::write(&socket, b"").unwrap();
    chmod(&socket, 0o600).unwrap();
    assert!(!opens(), "regular file in place of gateway.sock");
}
