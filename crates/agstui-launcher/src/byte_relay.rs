use local_peer_auth::{PeerPolicy, current_user_home, verify_connected_peer};
use rustix::event::{PollFd, PollFlags as Ready, poll};
use rustix::{fs, net, process};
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
    let peer = verify_connected_peer(fd.as_fd(), &rule).map_err(|_| ErrorKind::PermissionDenied)?;
    crate::require_release_hash(peer.cdhash, option_env!("AGSTUI_GATEWAY_CDHASH"))?;
    Ok(fd)
}
pub fn connect_gateway() -> Result<OwnedFd> {
    use fs::{Mode, OFlags as F};
    let flags = F::DIRECTORY | F::NOFOLLOW | F::CLOEXEC | F::RDONLY;
    let home = current_user_home().map_err(Error::other)?;
    let mut dir = fs::open(home, flags, Mode::empty())?;
    for name in [".agentstudio", "tui"] {
        dir = fs::openat(dir, name, flags, Mode::empty())?;
        let stat = fs::fstat(&dir)?;
        if stat.st_uid != process::geteuid().as_raw() || stat.st_mode & 0o077 != 0 {
            return Err(ErrorKind::PermissionDenied.into());
        }
    }
    // Single-threaded launcher, after spawn. Resolve the socket from the checked directory.
    process::fchdir(dir)?;
    let fd = net::socket(net::AddressFamily::UNIX, net::SocketType::STREAM, None)?;
    rustix::io::fcntl_setfd(&fd, rustix::io::FdFlags::CLOEXEC)?;
    fs::fcntl_setfl(&fd, F::NONBLOCK)?;
    let result = net::connect(&fd, &net::SocketAddrUnix::new("gateway.sock")?);
    process::chdir("/")?;
    if result == Err(rustix::io::Errno::INPROGRESS) {
        let mut pending = [PollFd::new(&fd, Ready::OUT)];
        let limit = Duration::from_secs(5).try_into().map_err(|_| BAD)?;
        if poll(&mut pending, Some(&limit))? == 0 {
            return Err(ErrorKind::TimedOut.into());
        }
        net::sockopt::socket_error(&fd)??;
    } else {
        result?
    }
    verify_gateway(fd)
}
struct Stream {
    id: u32,
    socket: UnixStream,
    closed: bool,
    last: Duration,
}
fn flush(mut socket: &UnixStream, bytes: &mut Vec<u8>) -> Result<()> {
    match socket.write(bytes) {
        Ok(0) => return Err(ErrorKind::WriteZero.into()),
        Ok(n) => drop(bytes.drain(..n)),
        Err(e) if e.kind() == ErrorKind::WouldBlock => (),
        Err(e) => return Err(e),
    }
    Ok(())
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
        events.set(Ready::IN, writing.is_none());
        events.set(Ready::OUT, !output.is_empty());
        let mut fds = Vec::with_capacity(MAX_CONCURRENT_STREAMS + 1);
        fds.push(PollFd::new(&ui, events));
        for stream in &streams {
            let mut interest = Ready::empty();
            interest.set(Ready::IN, output.is_empty() && writing != Some(stream.id));
            interest.set(Ready::OUT, writing == Some(stream.id));
            if !interest.is_empty() {
                fds.push(PollFd::new(&stream.socket, interest));
            }
        }
        rustix::io::retry_on_intr(|| poll(&mut fds, Some(&tick)))?;
        let (parent, peers) = fds.split_first().ok_or(BAD)?;
        let ready = parent.revents();
        let ready_peer = peers.iter().find(|p| !p.revents().is_empty());
        let active = ready_peer.map(|p| p.as_fd().as_raw_fd());
        let upstream = streams
            .iter()
            .position(|s| Some(s.socket.as_raw_fd()) == active);
        drop(fds);
        let now = clock();
        let expired = |s: &Stream| now.saturating_sub(s.last) > IDLE_LIMIT;
        if streams.iter().any(expired) {
            return Err(ErrorKind::TimedOut.into());
        }
        if ready.contains(Ready::OUT) {
            flush(&ui, &mut output)?;
        }
        if let Some(index) = upstream {
            let stream = streams.get_mut(index).ok_or(BAD)?;
            stream.last = now;
            if writing == Some(stream.id) {
                flush(&stream.socket, &mut input)?;
                if input.is_empty() {
                    writing = None
                }
            } else if output.is_empty() {
                let n = stream.socket.read(&mut scratch)?;
                output.extend(stream.id.to_le_bytes());
                output.push(if n == 0 { 3 } else { 2 });
                output.extend(u32::try_from(n).map_err(|_| BAD)?.to_le_bytes());
                output.extend_from_slice(scratch.get(..n).ok_or(BAD)?);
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
        let n = ui.read(scratch.get_mut(..need - input.len()).ok_or(BAD)?)?;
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
                let socket = UnixStream::from(connect_upstream()?);
                socket.set_nonblocking(true)?;
                streams.push(Stream {
                    id,
                    socket,
                    last: now,
                    closed: false,
                });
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
                stream.socket.shutdown(Shutdown::Write)?;
                stream.closed = true;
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
