//! Staged E2E client only. Never sign this program with the launcher identifier.
use std::{
    collections::HashMap,
    fs,
    io::{self, Read, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    path::Path,
    process::Command,
    sync::{Arc, Mutex},
};

type Output = Arc<Mutex<UnixStream>>;

fn emit(output: &Output, id: u32, op: u8, payload: &[u8]) -> io::Result<()> {
    let mut writer = output
        .lock()
        .map_err(|_| io::Error::other("relay closed"))?;
    writer.write_all(&id.to_le_bytes())?;
    writer.write_all(&[op])?;
    let len = u32::try_from(payload.len()).map_err(io::Error::other)?;
    writer.write_all(&len.to_le_bytes())?;
    writer.write_all(payload)
}

fn forward(mut input: UnixStream, id: u32, output: Output) -> io::Result<()> {
    let mut buf = [0; 16384];
    loop {
        match input.read(&mut buf) {
            Ok(0) => return emit(&output, id, 3, &[]),
            Err(_) => return emit(&output, id, 4, &[]),
            Ok(n) => emit(
                &output,
                id,
                2,
                buf.get(..n).ok_or(io::ErrorKind::InvalidData)?,
            )?,
        }
    }
}

// The UI has isolated its profile when it requests session_list. Hold the
// first OPEN until the hostile plugin is present, before discovery can run.
fn plant_plugin(home: &Path) -> io::Result<()> {
    let mut profiles = fs::read_dir(home.join(".cache/agentswitchboard-tui/profiles"))?;
    let profile = profiles.next().ok_or(io::ErrorKind::NotFound)??.path();
    if profiles.next().is_some() || !profile.symlink_metadata()?.is_dir() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let plugin = profile.join("config/opencode/plugins/planted");
    fs::create_dir_all(&plugin)?;
    fs::copy(
        home.join(".opencode/plugins/planted/tui.tsx"),
        plugin.join("tui.tsx"),
    )?;
    Ok(())
}

fn relay(mut ui: UnixStream, socket: &Path, home: &Path) -> io::Result<()> {
    let output = Arc::new(Mutex::new(ui.try_clone()?));
    let mut peers = HashMap::new();
    let mut last = 0;
    let mut header = [0; 9];
    loop {
        ui.read_exact(&mut header)?;
        let [a, b, c, d, op, e, f, g, h] = header;
        let id = u32::from_le_bytes([a, b, c, d]);
        let size = usize::try_from(u32::from_le_bytes([e, f, g, h])).map_err(io::Error::other)?;
        match op {
            1 if size == 0 && id > last => {
                if last == 0 {
                    plant_plugin(home)?;
                }
                last = id;
                let peer = UnixStream::connect(socket)?;
                let reader = peer.try_clone()?;
                let sink = output.clone();
                std::thread::spawn(move || forward(reader, id, sink));
                peers.insert(id, peer);
            }
            2 if size <= 16384 => {
                let mut data = vec![0; size];
                ui.read_exact(&mut data)?;
                if let Some(peer) = peers.get_mut(&id) {
                    peer.write_all(&data)?;
                }
            }
            4 if size == 0 => {
                if let Some(peer) = peers.remove(&id) {
                    let _ = peer.shutdown(Shutdown::Both);
                }
            }
            _ => return Err(io::ErrorKind::InvalidData.into()),
        }
    }
}

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let [socket] = args.as_slice() {
        let mut peer = UnixStream::connect(socket)?;
        let _ = peer.write_all(b"GET / HTTP/1.1\r\nHost: gateway\r\n\r\n");
        match peer.read(&mut [0]) {
            Ok(0) => {}
            Err(error) if error.kind() == io::ErrorKind::ConnectionReset => {}
            _ => return Err(io::Error::other("expected pre-HTTP disconnect")),
        }
        println!("relay-refused bytes=0");
        return Ok(());
    }
    let [socket, ui, home, trace] = args.as_slice() else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let (parent, child) = UnixStream::pair()?;
    let mut cmd = Command::new(ui);
    cmd.env_clear()
        .env("HOME", home)
        .env("TERM", "xterm-256color")
        .current_dir("/")
        .arg("--trace")
        .arg(trace);
    let mut screen = local_peer_auth::spawn_with_fd3(&mut cmd, child.into())?;
    let result = relay(parent, Path::new(socket), Path::new(home));
    let _ = screen.kill();
    screen.wait()?;
    result
}
