//! The daemon's HTTP/1.1 client for the Router's session read tools on
//! `/mcp/session` (`mac-cutover/DEL-15`): one `tools/call` per request, each on
//! its own connection, so dropping the call closes the connection and the
//! Router sees its reader go (M10). Every call carries the gateway's
//! workspace ticket as `Authorization: SwitchboardTicket <token>`, so the
//! Router verifies it again itself (R2), and the selected reader id
//! as `mcp-session-id`, so the Router's page pins outlive one request. The
//! session command tools (M4) go over the same transport, each called once.
//!
//! Replies are kept as the Router's own bytes: a unary call's structured
//! content and each follow frame are handed on as received, never re-encoded
//! (R5).

use agentstudio_router_broker::peer_transport::{BrokerEndpoint, LocalPeerAuthenticator};
use std::net::SocketAddr;
use std::{path::PathBuf, sync::Arc};

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::{Request, header};
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use serde_json::value::RawValue;
use tokio::net::TcpStream;
use tokio::task::JoinHandle;

#[path = "router_admission.rs"]
mod router_admission;
use crate::router_sse_events::{SseDecodeError, SseEventDecoder};
use router_admission::{ConnectionPlace, Priority, RouterAdmission};

/// The Router's session read endpoint.
pub const ROUTER_SESSION_PATH: &str = "/mcp/session";
/// The notification every follow frame but the end arrives as.
pub const FOLLOW_FRAME_NOTIFICATION: &str = "notifications/switchboard/session_follow_frame";
/// The longest encoded ticket the Router reads (its 16,384-byte cap).
pub const MAX_CREDENTIAL_BYTES: usize = 16 * 1024;
/// The largest unary reply the daemon reads: more than any page, search or
/// inspect reply it asks for, whose budgets it sets.
pub const MAX_UNARY_REPLY_BYTES: usize = 1024 * 1024;
/// The largest single follow event the daemon reads: one frame within the
/// follow's byte budget, with its JSON-RPC wrapping.
pub const MAX_FOLLOW_EVENT_BYTES: usize = 1024 * 1024;

/// The session read tools the daemon calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouterReadTool {
    Inspect,
    Page,
    Search,
    WaitingApprovals,
    Capabilities,
    StartOptions,
    FilesFind,
    AccountOptions,
    Follow,
}

impl RouterReadTool {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Inspect => "session_read_inspect",
            Self::Page => "session_read_page",
            Self::Search => "session_read_search",
            Self::Capabilities => "session_capabilities",
            Self::StartOptions => "session_start_options",
            Self::AccountOptions => "session_account_options",
            Self::FilesFind => "session_files_find",
            Self::WaitingApprovals => "session_read_waiting_approvals",
            Self::Follow => "session_read_follow",
        }
    }
}

/// The session command tools the daemon calls (M4, gw/DEL-05): one call
/// each, never sent again, so a command acts at most once (R42).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouterCommandTool {
    Submit,
    StageBegin,
    StageAppend,
    StageFinalize,
    StageCancel,
    Status,
    BodyRange,
    SettingsChange,
    AccountSwitch,
}

impl RouterCommandTool {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Submit => "session_command_submit",
            Self::StageBegin => "session_command_stage_begin",
            Self::StageAppend => "session_command_stage_append",
            Self::StageFinalize => "session_command_stage_finalize",
            Self::StageCancel => "session_command_stage_cancel",
            Self::Status => "session_command_status",
            Self::AccountSwitch => "session_account_switch",
            Self::SettingsChange => "session_settings_change",
            Self::BodyRange => "session_command_body_range",
        }
    }
}

/// True for a header value of visible ASCII, as the Router reads credentials.
fn visible_ascii(bytes: &[u8]) -> bool {
    !bytes.is_empty() && bytes.iter().all(|byte| (0x21..=0x7e).contains(byte))
}

/// Central's workspace ticket as the Router reads it from the
/// `SwitchboardTicket` scheme.
#[derive(Clone, PartialEq, Eq)]
pub struct RouterCredential(String);

impl RouterCredential {
    /// The ticket's encoded bytes as a credential, or `None` when they are
    /// empty, over the Router's cap or not visible ASCII.
    pub fn from_ticket_bytes(bytes: &[u8]) -> Option<Self> {
        (bytes.len() <= MAX_CREDENTIAL_BYTES && visible_ascii(bytes))
            .then(|| Self(String::from_utf8_lossy(bytes).into_owned()))
    }

    fn header_value(&self) -> String {
        format!("SwitchboardTicket {}", self.0)
    }
}

impl std::fmt::Debug for RouterCredential {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "RouterCredential({} bytes)", self.0.len())
    }
}

/// The Router reader for a link or a single page pin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReaderSessionId(String);

impl ReaderSessionId {
    pub fn new(value: String) -> Option<Self> {
        visible_ascii(value.as_bytes()).then_some(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Why a Router call produced no reply.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RouterCallError {
    #[error("the Router could not be reached: {0}")]
    Unreachable(String),
    #[error("the Router answered HTTP {0}")]
    HttpStatus(u16),
    #[error("the Router's reply could not be read: {0}")]
    MalformedReply(&'static str),
    #[error("the Router's follow stream broke: {0}")]
    StreamBroken(String),
}

/// One tool result's structured content, as the Router's bytes.
#[derive(Debug)]
pub struct ToolReply(Box<RawValue>);

impl ToolReply {
    pub fn as_str(&self) -> &str {
        self.0.get()
    }

    pub fn into_raw(self) -> Box<RawValue> {
        self.0
    }
}

/// How a follow call answered.
#[derive(Debug)]
pub enum FollowReply {
    /// One JSON reply: the follow ended before it started (the machine-wide
    /// unavailable ending).
    Ended(ToolReply),
    /// An event stream of frames, the end frame last as the call's result.
    Stream(RouterFollowStream),
}

/// One event of a follow stream.
#[derive(Debug)]
pub enum FollowStreamEvent {
    /// A frame before the end, as the Router's bytes.
    Frame(Box<RawValue>),
    /// The end frame, the call's result.
    End(ToolReply),
}

/// A connection's driver, stopped when its call is dropped.
#[derive(Debug)]
struct ConnectionDriver(JoinHandle<()>);

impl Drop for ConnectionDriver {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// An open follow stream. Dropping it closes the connection.
#[derive(Debug)]
pub struct RouterFollowStream {
    catalog: Arc<tokio::sync::Mutex<Option<router_version::Catalog>>>,
    body: Incoming,
    decoder: SseEventDecoder,
    ready: std::collections::VecDeque<String>,
    _driver: ConnectionDriver,
}

impl RouterFollowStream {
    /// The next event, or `None` once the Router closed the stream.
    pub async fn next_event(&mut self) -> Result<Option<FollowStreamEvent>, RouterCallError> {
        loop {
            if let Some(data) = self.ready.pop_front() {
                return parse_follow_event(&data).map(Some);
            }
            let Some(frame) = self.body.frame().await else {
                *self.catalog.lock().await = None;
                return Ok(None);
            };
            if frame.is_err() {
                *self.catalog.lock().await = None;
            }
            let frame = frame.map_err(|error| RouterCallError::StreamBroken(error.to_string()))?;
            if let Ok(data) = frame.into_data() {
                let events = self.decoder.feed(&data).map_err(|error| match error {
                    SseDecodeError::EventTooLarge { .. } => {
                        RouterCallError::MalformedReply("a follow event past its bound")
                    }
                    SseDecodeError::NotText => {
                        RouterCallError::MalformedReply("a follow event not UTF-8")
                    }
                })?;
                self.ready.extend(events);
            }
        }
    }
}

#[derive(Deserialize)]
struct RpcMessage {
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    params: Option<NotificationParams>,
    #[serde(default)]
    result: Option<RpcResult>,
}

#[derive(Deserialize)]
struct NotificationParams {
    frame: Box<RawValue>,
}

#[derive(Deserialize)]
struct RpcResult {
    #[serde(rename = "structuredContent")]
    structured_content: Box<RawValue>,
}

fn parse_unary(body: &[u8]) -> Result<ToolReply, RouterCallError> {
    let message: RpcMessage = serde_json::from_slice(body)
        .map_err(|_| RouterCallError::MalformedReply("not a JSON-RPC message"))?;
    message
        .result
        .map(|result| ToolReply(result.structured_content))
        .ok_or(RouterCallError::MalformedReply("no structured result"))
}

fn parse_follow_event(data: &str) -> Result<FollowStreamEvent, RouterCallError> {
    let message: RpcMessage = serde_json::from_str(data)
        .map_err(|_| RouterCallError::MalformedReply("a follow event not JSON-RPC"))?;
    match (message.method.as_deref(), message.params, message.result) {
        (Some(FOLLOW_FRAME_NOTIFICATION), Some(params), None) => {
            Ok(FollowStreamEvent::Frame(params.frame))
        }
        (None, None, Some(result)) => {
            Ok(FollowStreamEvent::End(ToolReply(result.structured_content)))
        }
        _ => Err(RouterCallError::MalformedReply(
            "an unexpected follow event",
        )),
    }
}

/// Calls the Router at one address.
#[derive(Clone, Debug)]
pub struct RouterHttpClient {
    admission: Arc<std::sync::OnceLock<Arc<RouterAdmission>>>,
    background: bool,
    catalog: Arc<tokio::sync::Mutex<Option<router_version::Catalog>>>,
    transport: RouterTransport,
}
#[derive(Clone)]
pub enum RouterTransport {
    Tcp(SocketAddr),
    UnixSocket {
        path: PathBuf,
        authenticator: Arc<dyn LocalPeerAuthenticator>,
    },
}
impl std::fmt::Debug for RouterTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Tcp(addr) => write!(f, "Tcp({addr})"),
            Self::UnixSocket { .. } => f.write_str("UnixSocket"),
        }
    }
}

impl RouterHttpClient {
    pub fn new(address: SocketAddr) -> Self {
        Self {
            transport: RouterTransport::Tcp(address),
            catalog: Arc::default(),
            admission: Arc::default(),
            background: false,
        }
    }

    pub fn with_transport(transport: RouterTransport) -> Self {
        Self {
            transport,
            catalog: Arc::default(),
            admission: Arc::default(),
            background: false,
        }
    }
    // All clients cloned by the bridge share this gate, including previously
    // cloned handles and the pin reader's deferred DELETE.
    pub(crate) fn bind_clock(&self, clock: Arc<dyn agentstudio_link_core::LinkClock>) {
        self.admission
            .get_or_init(|| Arc::new(RouterAdmission::new(clock)));
    }
    pub(crate) fn background(&self) -> Self {
        Self {
            background: true,
            ..self.clone()
        }
    }
    fn priority(&self, tool: &str) -> Priority {
        if self.background {
            return Priority::Background;
        }
        match tool {
            "session_command_stage_begin"
            | "session_command_stage_append"
            | "session_command_stage_finalize" => Priority::Upload,
            "session_read_follow" | "session_read_page" | "session_read_waiting_approvals" => {
                Priority::Front
            }
            "session_command_submit"
            | "session_settings_change"
            | "session_command_stage_cancel" => Priority::Person,
            _ => Priority::Background,
        }
    }
    pub fn address(&self) -> Option<SocketAddr> {
        match self.transport {
            RouterTransport::Tcp(address) => Some(address),
            RouterTransport::UnixSocket { .. } => None,
        }
    }

    /// Calls a unary read tool with `arguments` (the tool's request object).
    pub async fn call(
        &self,
        tool: RouterReadTool,
        arguments: &serde_json::Value,
        credential: &RouterCredential,
        reader: &ReaderSessionId,
    ) -> Result<ToolReply, RouterCallError> {
        self.unary(tool.name(), arguments, credential, reader).await
    }

    /// Calls a command tool once with `arguments` (the Router's request
    /// object), on the same transport as a unary read: nothing retries it.
    pub async fn call_command(
        &self,
        tool: RouterCommandTool,
        arguments: &serde_json::Value,
        credential: &RouterCredential,
        reader: &ReaderSessionId,
    ) -> Result<ToolReply, RouterCallError> {
        self.unary(tool.name(), arguments, credential, reader).await
    }

    async fn unary(
        &self,
        tool_name: &str,
        arguments: &serde_json::Value,
        credential: &RouterCredential,
        reader: &ReaderSessionId,
    ) -> Result<ToolReply, RouterCallError> {
        let Some(arguments) = self
            .prepare(tool_name, arguments, credential, reader)
            .await?
        else {
            return router_version::older();
        };
        let result = async {
            let (response, _driver) = self.send(tool_name, &arguments, credential, reader).await?;
            let body = Limited::new(response.into_body(), MAX_UNARY_REPLY_BYTES)
                .collect()
                .await
                .map_err(|_| RouterCallError::MalformedReply("a reply past its bound or broken"))?
                .to_bytes();
            if router_version::unknown(&body) {
                *self.catalog.lock().await = None;
                return router_version::older();
            }
            parse_unary(&body)
        }
        .await;
        if result.is_err() {
            *self.catalog.lock().await = None;
        }
        result
    }

    /// Opens a follow with `arguments` (the follow request object).
    pub async fn follow(
        &self,
        arguments: &serde_json::Value,
        credential: &RouterCredential,
        reader: &ReaderSessionId,
    ) -> Result<FollowReply, RouterCallError> {
        let name = RouterReadTool::Follow.name();
        let Some(arguments) = self.prepare(name, arguments, credential, reader).await? else {
            return router_version::older().map(FollowReply::Ended);
        };
        let result = async {
            let (response, driver) = self.send(name, &arguments, credential, reader).await?;
            let event_stream = response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.starts_with("text/event-stream"));
            if !event_stream {
                let body = Limited::new(response.into_body(), MAX_UNARY_REPLY_BYTES)
                    .collect()
                    .await
                    .map_err(|_| {
                        RouterCallError::MalformedReply("a reply past its bound or broken")
                    })?
                    .to_bytes();
                return parse_unary(&body).map(FollowReply::Ended);
            }
            Ok(FollowReply::Stream(RouterFollowStream {
                body: response.into_body(),
                decoder: SseEventDecoder::new(MAX_FOLLOW_EVENT_BYTES),
                ready: std::collections::VecDeque::new(),
                _driver: driver,
                catalog: self.catalog.clone(),
            }))
        }
        .await;
        if result.is_err() {
            *self.catalog.lock().await = None;
        }
        result
    }

    async fn send(
        &self,
        tool_name: &str,
        arguments: &serde_json::Value,
        credential: &RouterCredential,
        reader: &ReaderSessionId,
    ) -> Result<(hyper::Response<Incoming>, ConnectionDriver), RouterCallError> {
        let body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": tool_name, "arguments": arguments },
        });
        self.exchange(
            self.priority(tool_name),
            Request::post(ROUTER_SESSION_PATH).header(header::CONTENT_TYPE, "application/json"),
            Bytes::from(serde_json::to_vec(&body).unwrap_or_default()),
            credential,
            reader,
        )
        .await
    }

    /// Releases the pins held by one page reader without retrying a failed close.
    pub async fn close_reader(
        &self,
        credential: &RouterCredential,
        reader: &ReaderSessionId,
    ) -> Result<(), RouterCallError> {
        self.exchange(
            Priority::Background,
            Request::delete(ROUTER_SESSION_PATH),
            Bytes::new(),
            credential,
            reader,
        )
        .await
        .map(|_| ())
    }

    async fn exchange(
        &self,
        priority: Priority,
        request: hyper::http::request::Builder,
        body: Bytes,
        credential: &RouterCredential,
        reader: &ReaderSessionId,
    ) -> Result<(hyper::Response<Incoming>, ConnectionDriver), RouterCallError> {
        let place = match self.admission.get() {
            Some(gate) => Some(gate.enter(priority).await),
            None => None,
        };
        let unreachable = |error: std::io::Error| RouterCallError::Unreachable(error.to_string());
        match &self.transport {
            RouterTransport::Tcp(address) => {
                let stream = TcpStream::connect(address).await.map_err(unreachable)?;
                Self::send_on(
                    place,
                    stream,
                    address.to_string(),
                    request,
                    body,
                    credential,
                    reader,
                )
                .await
            }
            RouterTransport::UnixSocket {
                path,
                authenticator,
            } => {
                let socket = BrokerEndpoint {
                    path: path.clone(),
                    authenticator: authenticator.clone(),
                }
                .connect()
                .await
                .map_err(unreachable)?;
                Self::send_on(
                    place,
                    socket,
                    "localhost".into(),
                    request,
                    body,
                    credential,
                    reader,
                )
                .await
            }
        }
    }
    async fn send_on(
        place: Option<ConnectionPlace>,
        stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
        host: String,
        request: hyper::http::request::Builder,
        body: Bytes,
        credential: &RouterCredential,
        reader: &ReaderSessionId,
    ) -> Result<(hyper::Response<Incoming>, ConnectionDriver), RouterCallError> {
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|error| RouterCallError::Unreachable(error.to_string()))?;
        let driver = ConnectionDriver(tokio::spawn(async move {
            let _closed = connection.await;
            drop(place);
        }));
        let request = request
            .header(header::HOST, host)
            .header(header::ACCEPT, "application/json, text/event-stream")
            .header(header::AUTHORIZATION, credential.header_value())
            .header("mcp-session-id", reader.as_str())
            .body(Full::new(body))
            .map_err(|_| RouterCallError::MalformedReply("the request could not be built"))?;
        let response = sender
            .send_request(request)
            .await
            .map_err(|error| RouterCallError::Unreachable(error.to_string()))?;
        if !response.status().is_success() {
            return Err(RouterCallError::HttpStatus(response.status().as_u16()));
        }
        Ok((response, driver))
    }
}

#[path = "router_version.rs"]
mod router_version;
#[cfg(test)]
#[path = "router_http_client_test.rs"]
mod tests;
