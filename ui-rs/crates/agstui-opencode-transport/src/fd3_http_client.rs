use crate::{Fd3MuxClient, RelayError, RelayStream};
use agentstudio_gateway_contract::local_gateway_wire::SSE_DATA_BYTES;
use bytes::{Buf, Bytes, BytesMut};

pub const MAX_HEADER_BYTES: usize = 65_536;
pub enum Method {
    Get,
    Post,
}

pub struct Fd3HttpClient {
    mux: Fd3MuxClient,
}
impl Fd3HttpClient {
    pub fn new(mux: Fd3MuxClient) -> Self {
        Self { mux }
    }
    pub async fn send(
        &self,
        method: Method,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Result<HttpResponse, RelayError> {
        let stream = self
            .mux
            .request(&request_bytes(method, headers, body)?)
            .await?;
        let mut input = HttpInput {
            stream,
            buffer: BytesMut::new(),
        };
        let head = input.through(b"\r\n\r\n").await?;
        let (status, content_type, mode) = decode_head(&head)?;
        Ok(HttpResponse {
            status,
            content_type,
            input,
            mode,
            lines: BytesMut::new(),
        })
    }
}

fn request_bytes(
    method: Method,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Result<Vec<u8>, RelayError> {
    let verb = match method {
        Method::Post => "POST",
        Method::Get => "GET",
    };
    let mut head = format!(
        "{verb} /mcp HTTP/1.1\r\nHost: agentstudio-gateway.invalid\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (key, value) in headers {
        if key.contains(['\r', '\n']) || value.contains(['\r', '\n']) {
            return Err(RelayError::Http);
        }
        let name = key.to_ascii_lowercase();
        if matches!(
            name.as_str(),
            "accept"
                | "agentstudio-wire-version"
                | "content-type"
                | agentstudio_gateway_contract::observation_records::TURN_EVENTS_HEADER
                | agentstudio_gateway_contract::observation_records::WAITING_HEADER
                | agentstudio_gateway_contract::session_list_wire::DIRECTORY_HEADER
        ) {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
    }
    if head.len() > MAX_HEADER_BYTES {
        return Err(RelayError::Http);
    }
    head.push_str("\r\n");
    let mut wire = head.into_bytes();
    wire.extend_from_slice(body);
    Ok(wire)
}

struct HttpInput {
    stream: RelayStream,
    buffer: BytesMut,
}
impl HttpInput {
    async fn fill(&mut self) -> Result<bool, RelayError> {
        let Some(bytes) = self.stream.recv().await? else {
            return Ok(false);
        };
        self.buffer.extend_from_slice(&bytes);
        Ok(true)
    }
    async fn through(&mut self, delimiter: &[u8]) -> Result<Bytes, RelayError> {
        let mut start = 0;
        loop {
            if let Some(offset) = self
                .buffer
                .windows(delimiter.len())
                .skip(start)
                .position(|v| v == delimiter)
            {
                let end = start + offset;
                if end > MAX_HEADER_BYTES {
                    return Err(RelayError::Http);
                }
                let bytes = self.buffer.split_to(end);
                self.buffer.advance(delimiter.len());
                return Ok(bytes.freeze());
            }
            start = self.buffer.len().saturating_sub(delimiter.len() - 1);
            if start > MAX_HEADER_BYTES || !self.fill().await? {
                return Err(RelayError::Http);
            }
        }
    }
}

enum BodyMode {
    Fixed(usize),
    Close,
    ChunkSize,
    Chunk(usize),
    ChunkEnd,
}
fn field(line: &str) -> Result<(String, &str), RelayError> {
    let (name, value) = line.split_once(':').ok_or(RelayError::Http)?;
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_|~".contains(&b) || b == 96)
        || value.bytes().any(|b| b.is_ascii_control() && b != b'\t')
    {
        return Err(RelayError::Http);
    }
    Ok((name.to_ascii_lowercase(), value.trim_matches([' ', '\t'])))
}
fn decode_head(head: &[u8]) -> Result<(u16, String, BodyMode), RelayError> {
    if head.len() > MAX_HEADER_BYTES {
        return Err(RelayError::Http);
    }
    let mut lines = std::str::from_utf8(head)
        .map_err(|_| RelayError::Http)?
        .split("\r\n");
    let line = lines
        .next()
        .and_then(|v| v.strip_prefix("HTTP/1.1 "))
        .filter(|s| !s.contains(['\r', '\n']))
        .ok_or(RelayError::Http)?;
    let code = line
        .split(' ')
        .next()
        .filter(|s| s.len() == 3)
        .ok_or(RelayError::Http)?;
    let status = code.parse::<u16>().map_err(|_| RelayError::Http)?;
    if !(200..600).contains(&status) {
        return Err(RelayError::Http);
    }
    let mut framing = None;
    let mut content_type = None;
    for line in lines {
        let (key, value) = field(line)?;
        match key.as_str() {
            "content-length" if framing.is_none() && value.bytes().all(|b| b.is_ascii_digit()) => {
                framing = Some(BodyMode::Fixed(
                    value.parse().map_err(|_| RelayError::Http)?,
                ))
            }
            "transfer-encoding" if framing.is_none() && value.eq_ignore_ascii_case("chunked") => {
                framing = Some(BodyMode::ChunkSize)
            }
            "content-type" if content_type.is_none() => {
                content_type = Some(
                    value
                        .split(';')
                        .next()
                        .unwrap_or_default()
                        .trim()
                        .to_ascii_lowercase(),
                )
            }
            "content-length" | "transfer-encoding" | "content-type" => {
                return Err(RelayError::Http);
            }
            _ => {}
        }
    }
    let mode = if matches!(status, 204 | 205 | 304) {
        BodyMode::Fixed(0)
    } else {
        framing.unwrap_or(BodyMode::Close)
    };
    Ok((status, content_type.unwrap_or_default(), mode))
}

pub struct HttpResponse {
    pub status: u16,
    pub content_type: String,
    input: HttpInput,
    mode: BodyMode,
    lines: BytesMut,
}
impl HttpResponse {
    async fn trailers(&mut self) -> Result<(), RelayError> {
        let mut total = 0;
        loop {
            let line = self.input.through(b"\r\n").await?;
            if line.is_empty() {
                return Ok(());
            }
            total += line.len() + 2;
            let (key, _) = field(std::str::from_utf8(&line).map_err(|_| RelayError::Http)?)?;
            if total > MAX_HEADER_BYTES
                || matches!(
                    key.as_str(),
                    "content-length" | "transfer-encoding" | "host"
                )
            {
                return Err(RelayError::Http);
            }
        }
    }
    async fn part(&mut self) -> Result<Option<Bytes>, RelayError> {
        loop {
            match self.mode {
                BodyMode::Fixed(0) => return Ok(None),
                BodyMode::ChunkSize => {
                    let line = self.input.through(b"\r\n").await?;
                    let digits = std::str::from_utf8(&line)
                        .map_err(|_| RelayError::Http)?
                        .split(';')
                        .next()
                        .ok_or(RelayError::Http)?;
                    if line.iter().any(u8::is_ascii_control)
                        || !digits.bytes().all(|b| b.is_ascii_hexdigit())
                    {
                        return Err(RelayError::Http);
                    }
                    let n = usize::from_str_radix(digits, 16).map_err(|_| RelayError::Http)?;
                    if n == 0 {
                        self.trailers().await?;
                        self.mode = BodyMode::Fixed(0)
                    } else {
                        self.mode = BodyMode::Chunk(n)
                    }
                }
                BodyMode::ChunkEnd => {
                    if !self.input.through(b"\r\n").await?.is_empty() {
                        return Err(RelayError::Http);
                    }
                    self.mode = BodyMode::ChunkSize;
                }
                BodyMode::Fixed(_) | BodyMode::Chunk(_) | BodyMode::Close => {
                    if self.input.buffer.is_empty() && !self.input.fill().await? {
                        return if matches!(self.mode, BodyMode::Close) {
                            Ok(None)
                        } else {
                            Err(RelayError::Http)
                        };
                    }
                    let mut n = self.input.buffer.len();
                    self.mode = match self.mode {
                        BodyMode::Fixed(left) => {
                            n = n.min(left);
                            BodyMode::Fixed(left - n)
                        }
                        BodyMode::Chunk(left) => {
                            n = n.min(left);
                            if left == n {
                                BodyMode::ChunkEnd
                            } else {
                                BodyMode::Chunk(left - n)
                            }
                        }
                        BodyMode::Close => BodyMode::Close,
                        BodyMode::ChunkEnd | BodyMode::ChunkSize => return Err(RelayError::Http),
                    };
                    return Ok(Some(self.input.buffer.split_to(n).freeze()));
                }
            }
        }
    }
    pub async fn bytes(mut self, limit: usize) -> Result<Vec<u8>, RelayError> {
        let mut body = Vec::new();
        while let Some(part) = self.part().await? {
            if part.len() > limit.saturating_sub(body.len()) {
                return Err(RelayError::BufferLimit);
            }
            body.extend_from_slice(&part);
        }
        Ok(body)
    }
    pub async fn next_event(&mut self) -> Result<Option<(String, String)>, RelayError> {
        let mut event = None;
        let mut data = None::<String>;
        let mut scanned = 0;
        loop {
            let Some(end) = self
                .lines
                .iter()
                .skip(scanned)
                .position(|b| *b == b'\n')
                .map(|i| i + scanned)
            else {
                scanned = self.lines.len();
                if scanned > SSE_DATA_BYTES + 7 {
                    return Err(RelayError::Event);
                }
                if let Some(part) = self.part().await? {
                    self.lines.extend_from_slice(&part);
                    continue;
                }
                if event.is_none() && self.lines.is_empty() {
                    return Ok(None);
                }
                return Err(RelayError::Event);
            };
            scanned = 0;
            let bytes = self.lines.split_to(end);
            self.lines.advance(1);
            let raw = std::str::from_utf8(&bytes).map_err(|_| RelayError::Event)?;
            let line = raw.strip_suffix('\r').unwrap_or(raw);
            if let Some(name) = line.strip_prefix("event:")
                && event.is_none()
                && line.len() <= 64
            {
                event = Some(name.trim_start().to_owned());
            } else if let Some(value) = line.strip_prefix("data:")
                && event.is_some()
            {
                let text = value.strip_prefix(' ').unwrap_or(value);
                let continuation = data.is_some();
                let joined = data.get_or_insert_with(String::new);
                if continuation {
                    joined.push('\n')
                }
                if joined.len() + text.len() > SSE_DATA_BYTES {
                    return Err(RelayError::Event);
                }
                joined.push_str(text);
            } else if line.is_empty() {
                return Ok(Some((
                    event.ok_or(RelayError::Event)?,
                    data.ok_or(RelayError::Event)?,
                )));
            } else {
                return Err(RelayError::Event);
            }
        }
    }
}
#[cfg(test)]
#[path = "fd3_http_client_test.rs"]
mod tests;
