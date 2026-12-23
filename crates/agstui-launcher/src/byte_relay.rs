use local_peer_auth::{PeerPolicy, current_user_home, verify_connected_peer};
use rustix::event::{PollFd, PollFlags as Ready, poll};
use rustix::{fs, net, process};
use std::io::ErrorKind::{Interrupted, WouldBlock};
use std::io::{Error, ErrorKind, Read, Result, Write};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::{net::Shutdown, time::Duration};
// Give the gateway's 86,400 s observation another 100 s to deliver its final bytes.
const IDLE_LIMIT: Duration = Duration::from_secs(86_500);
const MAX_CHUNK: usize = 16384;
const MAX_CONCURRENT_STREAMS: usize = 8;
const BAD: ErrorKind = ErrorKind::InvalidData;
fn verify_gateway(fd: OwnedFd) -> Result<OwnedFd> {
    let rule = PeerPolicy {
        identifier: if cfg!(debug_assertions) {
            "dev.shravansunder.agentstudio-gateway.debug"
        } else {
            "dev.shravansunder.agentstudio-gateway"
        },
        team_id: "974QD84WVC",
        allowed_cdhashes: None,
        require_empty_entitlements: true,
        require_hardened_runtime: true,
        allowed_entitlements: &[],
    };
    verify_connected_peer(fd.as_fd(), &rule).map_err(|_| ErrorKind::PermissionDenied)?;
    Ok(fd)
}
/// `~/.agentstudio` may be `0755` (owner or root, never group/world writable);
/// `tui` and `gateway.sock` stay private to this user.
fn open_gateway_directory(home: &std::path::Path) -> Result<OwnedFd> {
    use fs::{AtFlags, FileType, Mode, OFlags as F};
    let flags = F::DIRECTORY | F::NOFOLLOW | F::CLOEXEC | F::RDONLY;
    let euid = process::geteuid().as_raw();
    let mut dir = fs::open(home, flags, Mode::empty())?;
    for (name, private) in [(".agentstudio", false), ("tui", true)] {
        dir = fs::openat(dir, name, flags, Mode::empty())?;
        let stat = fs::fstat(&dir)?;
        let owner = stat.st_uid == euid || (!private && stat.st_uid == 0);
        if !owner || stat.st_mode & if private { 0o077 } else { 0o022 } != 0 {
            return Err(ErrorKind::PermissionDenied.into());
        }
    }
    let socket = fs::statat(&dir, "gateway.sock", AtFlags::SYMLINK_NOFOLLOW)?;
    if FileType::from_raw_mode(socket.st_mode) != FileType::Socket
        || socket.st_uid != euid
        || socket.st_mode & 0o077 != 0
    {
        return Err(ErrorKind::PermissionDenied.into());
    }
    Ok(dir)
}
pub fn connect_gateway() -> Result<OwnedFd> {
    use fs::OFlags as F;
    let dir = open_gateway_directory(&current_user_home().map_err(Error::other)?)?;
    // Single-threaded launcher, after spawn. Resolve the socket from the checked directory.
    process::fchdir(dir)?;
    let connect = (|| -> Result<OwnedFd> {
        let fd = net::socket(net::AddressFamily::UNIX, net::SocketType::STREAM, None)?;
        rustix::io::fcntl_setfd(&fd, rustix::io::FdFlags::CLOEXEC)?;
        fs::fcntl_setfl(&fd, F::NONBLOCK)?;
        let result = net::connect(&fd, &net::SocketAddrUnix::new("gateway.sock")?);
        if result == Err(rustix::io::Errno::INPROGRESS) {
            let mut pending = [PollFd::new(&fd, Ready::OUT)];
            let limit = Duration::from_secs(5).try_into().map_err(|_| BAD)?;
            if poll(&mut pending, Some(&limit))? == 0 {
                return Err(ErrorKind::TimedOut.into());
            }
            net::sockopt::socket_error(&fd)??;
        } else {
            result?;
        }
        Ok(fd)
    })();
    process::chdir("/")?;
    verify_gateway(connect?)
}
struct Stream {
    id: u32,
    socket: UnixStream,
    closed: bool,
    last: Duration,
}
fn push_frame(output: &mut Vec<u8>, id: u32, op: u8, data: &[u8]) -> Result<()> {
    output.extend(id.to_le_bytes());
    output.push(op);
    output.extend(u32::try_from(data.len()).map_err(|_| BAD)?.to_le_bytes());
    output.extend_from_slice(data);
    Ok(())
}
fn flush(mut socket: &UnixStream, bytes: &mut Vec<u8>) -> Result<()> {
    match socket.write(bytes) {
        Ok(0) => return Err(ErrorKind::WriteZero.into()),
        Ok(n) => drop(bytes.drain(..n)),
        Err(e) if matches!(e.kind(), WouldBlock | Interrupted) => (),
        Err(e) => return Err(e),
    }
    Ok(())
}
fn read_ui_frame(ui: &mut impl Read, bytes: &mut [u8]) -> Result<Option<usize>> {
    match ui.read(bytes) {
        Err(e) if matches!(e.kind(), Interrupted | WouldBlock) => Ok(None),
        result => result.map(Some),
    }
}
pub fn run_byte_relay(
    mut ui: UnixStream,
    mut connect_upstream: impl FnMut() -> Result<OwnedFd>,
    clock: impl Fn() -> Duration,
    mut exited: impl FnMut() -> Result<bool>,
) -> Result<()> {
    ui.set_nonblocking(true)?;
    let mut streams: Vec<Stream> = Vec::with_capacity(MAX_CONCURRENT_STREAMS);
    let mut input = Vec::with_capacity(MAX_CHUNK + 9);
    let mut output = Vec::with_capacity(MAX_CHUNK + 9);
    let mut writing = None;
    let mut high_water_id = 0;
    let mut need = 9;
    let mut scratch = vec![0; MAX_CHUNK];
    let tick = Duration::from_millis(250).try_into().map_err(|_| BAD)?;
    loop {
        let mut events = Ready::empty();
        let can_read = writing.is_none() && output.len() <= MAX_CHUNK + 9;
        events.set(Ready::IN, can_read);
        events.set(Ready::OUT, !output.is_empty());
        let mut fds = Vec::with_capacity(MAX_CONCURRENT_STREAMS + 1);
        let poll_ui = !events.is_empty();
        if poll_ui {
            fds.push(PollFd::new(&ui, events));
        }
        for stream in &streams {
            let mut interest = Ready::empty();
            interest.set(Ready::IN, output.is_empty() && writing != Some(stream.id));
            interest.set(Ready::OUT, writing == Some(stream.id));
            if !interest.is_empty() {
                fds.push(PollFd::new(&stream.socket, interest));
            }
        }
        rustix::io::retry_on_intr(|| poll(&mut fds, Some(&tick)))?;
        let (ready, peers) = if poll_ui {
            let (parent, peers) = fds.split_first().ok_or(BAD)?;
            (parent.revents(), peers)
        } else {
            (Ready::empty(), fds.as_slice())
        };
        let ready_peer = peers.iter().find(|p| !p.revents().is_empty());
        let active = ready_peer.map(|p| p.as_fd().as_raw_fd());
        let selected = |s: &Stream| Some(s.socket.as_raw_fd()) == active;
        let upstream = streams.iter().position(selected);
        drop(fds);
        let now = clock();
        let expired = |s: &Stream| now.saturating_sub(s.last) > IDLE_LIMIT;
        if streams.iter().any(expired) {
            return Err(ErrorKind::TimedOut.into());
        }
        if ready.intersects(Ready::OUT | Ready::HUP | Ready::ERR) && !output.is_empty() {
            flush(&ui, &mut output)?;
        }
        if let Some(index) = upstream {
            let stream = streams.get_mut(index).ok_or(BAD)?;
            stream.last = now;
            if writing == Some(stream.id) {
                if flush(&stream.socket, &mut input).is_err() {
                    push_frame(&mut output, stream.id, 4, &[])?;
                    streams.swap_remove(index);
                    input.clear();
                }
                if input.is_empty() {
                    writing = None
                }
            } else if output.is_empty() {
                let (op, n) = match stream.socket.read(&mut scratch) {
                    Ok(0) => (3, 0),
                    Ok(n) => (2, n),
                    Err(e) if matches!(e.kind(), WouldBlock | Interrupted) => continue,
                    Err(_) => (4, 0),
                };
                push_frame(&mut output, stream.id, op, scratch.get(..n).ok_or(BAD)?)?;
                if n == 0 {
                    streams.swap_remove(index);
                } else {
                    streams.rotate_left(index + 1);
                }
            }
        }
        if !ready.intersects(Ready::IN | Ready::HUP | Ready::ERR) || writing.is_some() {
            if exited()? {
                return Ok(());
            }
            continue;
        }
        let bytes = scratch.get_mut(..need - input.len()).ok_or(BAD)?;
        let Some(n) = read_ui_frame(&mut ui, bytes)? else {
            continue;
        };
        if n == 0 {
            return input.is_empty().then_some(()).ok_or(BAD.into());
        }
        input.extend_from_slice(scratch.get(..n).ok_or(BAD)?);
        if input.len() != need {
            continue;
        }
        let (header, _) = input.split_first_chunk::<9>().ok_or(BAD)?;
        let [a, b, c, d, op, e, f, g, h] = *header;
        let id = u32::from_le_bytes([a, b, c, d]);
        let len = usize::try_from(u32::from_le_bytes([e, f, g, h])).map_err(|_| BAD)?;
        let pos = streams.iter().position(|s| s.id == id);
        let known = (1..=high_water_id).contains(&id);
        match (op, len, pos) {
            (1, 0, None) if id > high_water_id && streams.len() < MAX_CONCURRENT_STREAMS => {
                high_water_id = id;
                match connect_upstream().and_then(|fd| {
                    let socket = UnixStream::from(fd);
                    socket.set_nonblocking(true)?;
                    Ok(socket)
                }) {
                    Ok(socket) => streams.push(Stream {
                        id,
                        socket,
                        last: now,
                        closed: false,
                    }),
                    Err(e) if e.kind() == ErrorKind::PermissionDenied => return Err(e),
                    Err(_) => push_frame(&mut output, id, 4, &[])?,
                }
            }
            (2, 0..=MAX_CHUNK, _) if known => {
                if pos.and_then(|i| streams.get(i)).is_some_and(|s| s.closed) {
                    return Err(BAD.into());
                }
                need = 9 + len;
                if input.len() < need {
                    continue;
                }
                need = 9;
                if pos.is_some() && len > 0 {
                    input.drain(..9);
                    writing = Some(id);
                    continue;
                }
            }
            (3 | 4, 0, None) if known => (),
            (3, 0, Some(i)) => {
                let stream = streams.get_mut(i).filter(|s| !s.closed).ok_or(BAD)?;
                if stream.socket.shutdown(Shutdown::Write).is_err() {
                    streams.swap_remove(i);
                    push_frame(&mut output, id, 4, &[])?;
                } else {
                    stream.closed = true;
                }
            }
            (4, 0, Some(i)) => {
                streams.swap_remove(i);
            }
            _ => return Err(BAD.into()),
        }
        input.clear();
    }
}
#[cfg(test)]
#[path = "byte_relay_test.rs"]
mod tests;
