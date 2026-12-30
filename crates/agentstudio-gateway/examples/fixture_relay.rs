#![expect(clippy::disallowed_methods, reason = "T-0368")]
//! Staged E2E client only. Never sign this program with the launcher identifier.
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    net::Shutdown,
    os::unix::fs::OpenOptionsExt,
    os::unix::net::UnixStream,
    path::Path,
    process::Command,
    sync::{Arc, Mutex},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

type Output = Arc<Mutex<UnixStream>>;
type Timing = Option<Arc<TimingLog>>;

struct TimingLog {
    file: Mutex<File>,
    elapsed_ns: Box<dyn Fn() -> u128 + Send + Sync>,
}

impl TimingLog {
    fn start(
        path: &Path,
        epoch_us: u128,
        elapsed_ns: impl Fn() -> u128 + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        writeln!(
            file,
            "{}",
            json!({"event":"start","mono_ns":0,"epoch_us":epoch_us})
        )?;
        Ok(Self {
            file: Mutex::new(file),
            elapsed_ns: Box::new(elapsed_ns),
        })
    }

    fn record(&self, id: u32, mut fields: Value) -> io::Result<()> {
        let mut file = self
            .file
            .lock()
            .map_err(|_| io::Error::other("timing log closed"))?;
        let object = fields.as_object_mut().ok_or(io::ErrorKind::InvalidInput)?;
        object.insert("stream".into(), json!(id));
        object.insert("mono_ns".into(), json!((self.elapsed_ns)()));
        let mut line = serde_json::to_vec(&fields)?;
        line.push(b'\n');
        file.write_all(&line)
    }
}

const TOOLS: &[&str] = &[
    "session_list",
    "session_focus",
    "session_read_page",
    "session_search",
    "session_read_search",
    "session_read_inspect",
    "provider_session_inspect",
    "events_observe",
    "session_approvals_list",
    "session_read_waiting_approvals",
    "approval_decide",
    "session_command_submit",
    "session_command_status",
    "session_command_body_range",
    "session_command_interrupt",
    "session_capabilities",
    "session_create",
    "session_files_find",
    "session_settings_change",
    "session_start_options",
    "session_attachment_begin",
    "session_attachment_append",
    "session_attachment_finalize",
    "session_attachment_cancel",
    "gateway_stats",
];

#[derive(Default)]
struct RequestPrefix {
    bytes: Vec<u8>,
    head_seen: bool,
}

impl RequestPrefix {
    // Return true when no more request bytes are needed. Only the known FD 3
    // route and tool names may reach disk, even for a malformed request.
    fn observe(&mut self, log: &TimingLog, id: u32, frame: &[u8]) -> io::Result<bool> {
        const LIMIT: usize = 8192;
        self.bytes
            .extend(frame.iter().take(LIMIT - self.bytes.len()));
        let full = self.bytes.len() == LIMIT;
        if !self.head_seen {
            let Some(end) = self.bytes.windows(2).position(|w| w == b"\r\n") else {
                return Ok(full);
            };
            let Some(line) = self
                .bytes
                .get(..end)
                .and_then(|b| std::str::from_utf8(b).ok())
            else {
                return Ok(true);
            };
            let mut parts = line.split_ascii_whitespace();
            let (Some(method @ ("POST" | "GET")), Some(uri)) = (parts.next(), parts.next()) else {
                return Ok(true);
            };
            let Some(path @ ("/mcp" | "/")) = uri.split(['?', '#']).next() else {
                return Ok(true);
            };
            log.record(id, json!({"event":"req_head","method":method,"path":path}))?;
            self.head_seen = true;
        }
        let Some(end) = self.bytes.windows(4).position(|w| w == b"\r\n\r\n") else {
            return Ok(full);
        };
        let body = self.bytes.get(end + 4..).unwrap_or_default();
        match serde_json::from_slice::<Value>(body) {
            Ok(call) => {
                if let Some(tool) = call.pointer("/params/name").and_then(Value::as_str)
                    && TOOLS.contains(&tool)
                {
                    log.record(id, json!({"event":"mcp_tool","tool":tool}))?;
                }
                Ok(true)
            }
            Err(error) => Ok(full || !error.is_eof()),
        }
    }
}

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

fn forward(mut input: UnixStream, id: u32, output: Output, timing: Timing) -> io::Result<()> {
    let mut buf = [0; 16384];
    let mut first = true;
    loop {
        let (op, n) = match input.read(&mut buf) {
            Ok(0) => (3, 0),
            Err(_) => (4, 0),
            Ok(n) => (2, n),
        };
        if let Some(log) = &timing {
            if n == 0 {
                let event = if op == 3 { "eof" } else { "reset" };
                log.record(id, json!({"event":event}))?;
            } else {
                if first {
                    log.record(id, json!({"event":"resp_first","bytes":n}))?;
                    first = false;
                }
                log.record(id, json!({"event":"resp_chunk","bytes":n}))?;
            }
        }
        emit(
            &output,
            id,
            op,
            buf.get(..n).ok_or(io::ErrorKind::InvalidData)?,
        )?;
        if n == 0 {
            return Ok(());
        }
    }
}

fn relay(mut ui: UnixStream, socket: &Path, home: &Path, timing: Timing) -> io::Result<()> {
    let output = Arc::new(Mutex::new(ui.try_clone()?));
    let mut peers = HashMap::new();
    let mut last = 0;
    loop {
        // EOF is clean only before the first byte of a new frame.
        let mut first = [0; 1];
        if ui.read(&mut first)? == 0 {
            return Ok(());
        }
        let mut rest = [0; 8];
        ui.read_exact(&mut rest)?;
        let [a] = first;
        let [b, c, d, op, e, f, g, h] = rest;
        let id = u32::from_le_bytes([a, b, c, d]);
        let size = usize::try_from(u32::from_le_bytes([e, f, g, h])).map_err(io::Error::other)?;
        match op {
            1 if size == 0 && id > last => {
                if last == 0 && home.join(".cache/agentswitchboard-tui").try_exists()? {
                    return Err(io::ErrorKind::AlreadyExists.into());
                }
                last = id;
                if let Some(log) = &timing {
                    log.record(id, json!({"event":"open"}))?;
                }
                let peer = UnixStream::connect(socket)?;
                let reader = peer.try_clone()?;
                let sink = output.clone();
                let log = timing.clone();
                std::thread::spawn(move || forward(reader, id, sink, log));
                peers.insert(
                    id,
                    (peer, timing.as_ref().map(|_| RequestPrefix::default())),
                );
            }
            2 if size <= 16384 => {
                let mut data = vec![0; size];
                ui.read_exact(&mut data)?;
                if let Some((peer, prefix)) = peers.get_mut(&id) {
                    if let (Some(log), Some(request)) = (&timing, prefix.as_mut())
                        && request.observe(log, id, &data)?
                    {
                        *prefix = None;
                    }
                    peer.write_all(&data)?;
                }
            }
            4 if size == 0 => {
                if let Some(log) = &timing {
                    log.record(id, json!({"event":"reset"}))?;
                }
                if let Some((peer, _)) = peers.remove(&id) {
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
    let (socket, ui, home, timing) = match args.as_slice() {
        [socket, ui, home] => (socket, ui, home, None),
        [socket, ui, home, flag, path] if flag == "--timing-log" => {
            let origin = Instant::now();
            let epoch = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(io::Error::other)?;
            let log = TimingLog::start(Path::new(path), epoch.as_micros(), move || {
                origin.elapsed().as_nanos()
            })?;
            (socket, ui, home, Some(Arc::new(log)))
        }
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    };
    let (parent, child) = UnixStream::pair()?;
    let mut cmd = Command::new(ui);
    cmd.env_clear()
        .env("HOME", home)
        .env("TERM", "xterm-256color")
        .current_dir("/");
    let mut screen = local_peer_auth::spawn_with_fd3(&mut cmd, child.into())?;
    drop(cmd);
    let result = relay(parent, Path::new(socket), Path::new(home), timing);
    if result.is_err() {
        let _ = screen.kill();
    }
    let status = screen.wait()?;
    result?;
    if !status.success() {
        return Err(io::Error::other(format!("ui exited with {status}")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::{fs::PermissionsExt, net::UnixListener};

    fn read_frame(ui: &mut UnixStream, op: u8, payload: &[u8]) {
        let mut frame = vec![0; 9 + payload.len()];
        ui.read_exact(&mut frame).unwrap();
        assert_eq!(&frame[..5], &[1, 0, 0, 0, op]);
        assert_eq!(&frame[9..], payload);
    }

    #[test]
    fn timing_tracks_split_requests_and_live_chunks_without_content() {
        let dir = tempfile::Builder::new().prefix("").tempdir().unwrap();
        let path = dir.path().join("log");
        let socket = dir.path().join("g");
        let listener = UnixListener::bind(&socket).unwrap();
        let log = TimingLog::start(&path, 123, || 456).unwrap();
        let (mut ui, parent) = UnixStream::pair().unwrap();
        let writer = Arc::new(Mutex::new(ui.try_clone().unwrap()));
        let home = dir.path().to_owned();
        let worker = std::thread::spawn(move || relay(parent, &socket, &home, Some(Arc::new(log))));
        emit(&writer, 1, 1, &[]).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        for part in [
            &b"POST /mcp?token=secret HTTP/1.1\r"[..],
            b"\nAuthorization: secret\r\n\r\n{\"params\":{\"arguments\":{\"name\":\"secret\"},",
            br#""name":"events_observe"}}"#,
        ] {
            emit(&writer, 1, 2, part).unwrap();
            let mut sent = vec![0; part.len()];
            peer.read_exact(&mut sent).unwrap();
            assert_eq!(sent, part);
        }
        for payload in [&b"secret"[..], b"secret SSE"] {
            peer.write_all(payload).unwrap();
            read_frame(&mut ui, 2, payload);
        }
        peer.shutdown(Shutdown::Write).unwrap();
        read_frame(&mut ui, 3, &[]);
        emit(&writer, 1, 4, &[]).unwrap();
        ui.shutdown(Shutdown::Write).unwrap();
        worker.join().unwrap().unwrap();

        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        let text = std::fs::read_to_string(path).unwrap();
        assert!(!text.contains("secret"));
        let rows: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(rows[0], json!({"event":"start","epoch_us":123,"mono_ns":0}));
        assert_eq!(
            rows.iter()
                .map(|r| r["event"].as_str().unwrap())
                .collect::<Vec<_>>(),
            [
                "start",
                "open",
                "req_head",
                "mcp_tool",
                "resp_first",
                "resp_chunk",
                "resp_chunk",
                "eof",
                "reset"
            ]
        );
        assert!(
            rows[1..]
                .iter()
                .all(|r| r["stream"] == 1 && r["mono_ns"] == 456)
        );
        assert_eq!(rows[2]["method"], "POST");
        assert_eq!(rows[2]["path"], "/mcp");
        assert_eq!(rows[3]["tool"], "events_observe");
        assert_eq!(rows[4]["bytes"], 6);
        assert_eq!(rows[5]["bytes"], 6);
        assert_eq!(rows[6]["bytes"], 10);
    }

    #[test]
    fn unknown_names_nested_names_and_oversized_bodies_are_never_logged() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("timing");
        let log = TimingLog::start(&path, 0, || 1).unwrap();
        assert!(TimingLog::start(&path, 0, || 1).is_err());
        for padding in [0, 16384] {
            let mut request = RequestPrefix::default();
            let body = json!({"params":{"arguments":{"name":"session_list","text":"x".repeat(padding)},
                "name":if padding == 0 {"secret"} else {"session_focus"}}});
            let data = format!("POST /mcp HTTP/1.1\r\n\r\n{body}");
            assert!(request.observe(&log, 2, data.as_bytes()).unwrap());
            assert!(request.bytes.len() <= 8192);
        }
        let text = std::fs::read_to_string(path).unwrap();
        assert_eq!(text.lines().count(), 3);
        assert!(!text.contains("secret") && !text.contains("mcp_tool"));
    }
}
