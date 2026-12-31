#[cfg(test)]
use agentstudio_gateway_contract::session_contract::InspectArguments;
use agentstudio_gateway_core::ports::runtime_clock::sleep_for;
use rustix::fs::{AtFlags, FileType, Mode, chmodat, statat, unlinkat};
#[cfg(test)]
use std::os::unix::fs::PermissionsExt;
use std::{
    convert::Infallible,
    io,
    os::fd::OwnedFd,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use http_body_util::{BodyExt, Limited};
use hyper::{Method, Request, body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use serde_json::value::RawValue;
use tokio::{net::UnixListener, sync::Semaphore, task::JoinSet};
use tokio_util::sync::CancellationToken;

use agentstudio_gateway_contract::{
    local_gateway_wire::{
        COMMAND_REQUEST_BYTES, EnvelopeCode, REQUEST_BYTES, ToolRequest, VERSION_HEADER,
        WIRE_VERSION,
    },
    session_contract::{EndpointRef, SessionRef},
};

use super::{
    GatewayResponse,
    http_response_encoding::{into_http, refusal},
    socket_parent_path::validate_private_socket_parent,
};
use crate::approvals::session_approval_source::SessionApprovalSource;
#[cfg(test)]
use crate::session::session_source::SessionSourceError;
use crate::{desktop_clock::ClockHyperTimer, peer_auth::LocalClientAuthenticator};
#[cfg(test)]
use agentstudio_gateway_contract::session_contract::ObserveArguments;
pub use agentstudio_gateway_core::service::MAX_CONCURRENT_OBSERVATIONS;
use agentstudio_gateway_core::service::{
    GatewayCallOutcome, GatewayService, GatewayToolCall, SUBMIT_TOOL,
};
use agentstudio_link_core::LinkClock;

use crate::peer_auth::GatewayPeerAuth;
use crate::remote::central_session_list::CentralSessionListSource;
use crate::session::{
    gateway_scope::GatewayScope, page_service::ReadLimits, session_source::SessionSource,
    session_workspace_ext::SessionWorkspaceExtSource,
};

#[derive(Debug, thiserror::Error)]
pub enum GatewayError {
    #[error("Gateway requires an owner-private socket directory")]
    PrivateDirectoryRequired,
    #[error("Gateway socket I/O: {0}")]
    SocketIo(#[from] io::Error),
}

const TRANSIENT_ACCEPT_BACKOFF: Duration = Duration::from_millis(50);

fn recover_stale_socket(
    path: &Path,
    directory: &OwnedFd,
    name: &std::ffi::OsStr,
) -> io::Result<()> {
    use rustix::{fs, io::Errno, net, process::geteuid};
    let before = match statat(directory, name, AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => return Ok(()),
        result => result?,
    };
    if FileType::from_raw_mode(before.st_mode) != FileType::Socket
        || before.st_uid != geteuid().as_raw()
    {
        return Err(io::ErrorKind::AddrInUse.into());
    }
    let probe = net::socket(net::AddressFamily::UNIX, net::SocketType::STREAM, None)?;
    rustix::io::fcntl_setfd(&probe, rustix::io::FdFlags::CLOEXEC)?;
    fs::fcntl_setfl(&probe, fs::OFlags::NONBLOCK)?;
    match net::connect(&probe, &net::SocketAddrUnix::new(path)?) {
        Err(Errno::CONNREFUSED | Errno::NOENT) => {}
        _ => return Err(io::ErrorKind::AddrInUse.into()),
    }
    let after = match statat(directory, name, AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => return Ok(()),
        result => result?,
    };
    if (before.st_dev, before.st_ino) != (after.st_dev, after.st_ino)
        || FileType::from_raw_mode(after.st_mode) != FileType::Socket
        || after.st_uid != geteuid().as_raw()
    {
        return Err(io::ErrorKind::AddrInUse.into());
    }
    unlinkat(directory, name, AtFlags::empty())?;
    Ok(())
}

fn transient_accept(error: &io::Error) -> bool {
    use rustix::io::Errno;
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::Interrupted
            | io::ErrorKind::WouldBlock
    ) || error.raw_os_error().is_some_and(|code| {
        code == Errno::MFILE.raw_os_error() || code == Errno::NFILE.raw_os_error()
    })
}

trait UnixAccept {
    async fn accept_stream(&mut self) -> io::Result<tokio::net::UnixStream>;
}
impl UnixAccept for UnixListener {
    async fn accept_stream(&mut self) -> io::Result<tokio::net::UnixStream> {
        self.accept().await.map(|(socket, _)| socket)
    }
}

pub const MAX_CONCURRENT_GATEWAY_CONNECTIONS: usize = 32;
pub struct GatewayServer<Source> {
    listener: UnixListener,
    directory_settled: Option<tokio::sync::oneshot::Receiver<()>>,
    socket: OwnedSocket,
    peer_auth: Arc<dyn LocalClientAuthenticator>,
    service: GatewayService<Source>,
}
impl<Source: SessionSource + 'static> GatewayServer<Source> {
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn LinkClock>) -> Self {
        self.service = self.service.with_clock(clock);
        self
    }

    /// Lists and answers approvals through `approvals`, never over the link (R51).
    #[must_use]
    pub fn with_approval_source(mut self, approvals: impl SessionApprovalSource + 'static) -> Self {
        self.service = self.service.with_approval_source(approvals);
        self
    }

    #[must_use]
    pub fn with_workspace_ext_source(
        mut self,
        source: impl SessionWorkspaceExtSource + 'static,
    ) -> Self {
        self.service = self.service.with_workspace_ext_source(source);
        self
    }

    /// Answers `session_list` from Central's list, never over the link (R38).
    #[must_use]
    pub fn with_central_session_list(
        mut self,
        list: impl CentralSessionListSource + 'static,
    ) -> Self {
        self.service = self.service.with_central_session_list(list);
        self
    }

    pub async fn bind(
        socket_path: &Path,
        source: Source,
        allowed_target: SessionRef,
    ) -> Result<Self, GatewayError> {
        Self::bind_with_read_limits(socket_path, source, allowed_target, ReadLimits::CANDIDATE)
            .await
    }

    /// Bind with explicit read bounds (`A13`/`A22`/`A23` measurement and verification runs).
    pub async fn bind_with_read_limits(
        socket_path: &Path,
        source: Source,
        allowed_target: SessionRef,
        read_limits: ReadLimits,
    ) -> Result<Self, GatewayError> {
        Self::bind_scoped(
            socket_path,
            source,
            GatewayScope::Single(allowed_target),
            read_limits,
        )
        .await
    }

    /// Bind one gateway for every session of one machine's endpoint (M11): the screen's tabs
    /// of that machine share it.
    pub async fn bind_for_endpoint(
        socket_path: &Path,
        source: Source,
        endpoint: EndpointRef,
    ) -> Result<Self, GatewayError> {
        Self::bind_for_endpoint_with_read_limits(
            socket_path,
            source,
            endpoint,
            ReadLimits::CANDIDATE,
        )
        .await
    }

    /// As `bind_for_endpoint`, with explicit read bounds.
    pub async fn bind_for_endpoint_with_read_limits(
        socket_path: &Path,
        source: Source,
        endpoint: EndpointRef,
        read_limits: ReadLimits,
    ) -> Result<Self, GatewayError> {
        Self::bind_scoped(
            socket_path,
            source,
            GatewayScope::Endpoint(endpoint),
            read_limits,
        )
        .await
    }

    #[cfg(any(test, feature = "fixture-gateway"))]
    #[must_use]
    pub fn with_fixture_peer(self) -> Self {
        self.with_peer_auth(GatewayPeerAuth::FixtureUidOnly)
            .with_local_activity()
    }

    pub(crate) fn with_local_activity(mut self) -> Self {
        self.service = self.service.with_local_activity();
        self
    }
    pub(crate) fn with_peer_auth(mut self, policy: GatewayPeerAuth) -> Self {
        self.peer_auth = Arc::new(policy);
        self
    }

    pub(crate) async fn bind_scoped(
        socket_path: &Path,
        source: Source,
        scope: GatewayScope,
        read_limits: ReadLimits,
    ) -> Result<Self, GatewayError> {
        Self::bind_on_clock(
            socket_path,
            source,
            scope,
            read_limits,
            crate::desktop_clock::process_clock(),
        )
        .await
    }
    pub(crate) async fn bind_on_clock(
        socket_path: &Path,
        source: Source,
        scope: GatewayScope,
        read_limits: ReadLimits,
        clock: Arc<dyn LinkClock>,
    ) -> Result<Self, GatewayError> {
        let path = socket_path.to_owned();
        let (path, directory, name) =
            tokio::task::spawn_blocking(move || validate_private_socket_parent(&path))
                .await
                .map_err(io::Error::other)?
                .map_err(|error| match error.kind() {
                    io::ErrorKind::PermissionDenied | io::ErrorKind::InvalidInput => {
                        GatewayError::PrivateDirectoryRequired
                    }
                    _ => GatewayError::SocketIo(error),
                })?;
        // Serialize recovery through listen so a second gateway cannot unlink
        // the first one's newly bound socket before it starts accepting.
        use rustix::fs::{FlockOperation, flock};
        flock(&directory, FlockOperation::NonBlockingLockExclusive).map_err(|error| {
            if error == rustix::io::Errno::AGAIN {
                io::Error::from(io::ErrorKind::AddrInUse)
            } else {
                io::Error::from(error)
            }
        })?;
        recover_stale_socket(&path, &directory, &name)?;
        let listener = UnixListener::bind(&path)?;
        let entry =
            statat(&directory, &name, AtFlags::SYMLINK_NOFOLLOW).map_err(io::Error::from)?;
        if FileType::from_raw_mode(entry.st_mode) != FileType::Socket {
            return Err(GatewayError::PrivateDirectoryRequired);
        }
        let socket = OwnedSocket {
            path,
            directory,
            name,
            device: entry.st_dev,
            inode: entry.st_ino,
        };
        chmodat(
            &socket.directory,
            &socket.name,
            Mode::from_raw_mode(0o600),
            AtFlags::empty(),
        )
        .map_err(io::Error::from)?;
        flock(&socket.directory, FlockOperation::Unlock).map_err(io::Error::from)?;
        Ok(Self {
            listener,
            directory_settled: None,
            socket,
            peer_auth: Arc::new(GatewayPeerAuth::LauncherOnly),
            service: GatewayService::new(source, scope, read_limits, clock)
                .with_diagnostics(Arc::new(crate::desktop_diagnostics::StderrDiagnosticSink)),
        })
    }
    /// Clients can connect immediately. Existing operators also need a signal
    /// that reads no longer race the initial directory walk.
    pub(crate) fn with_directory_readiness(
        mut self,
        settled: tokio::sync::oneshot::Receiver<()>,
    ) -> Self {
        self.directory_settled = Some(settled);
        self
    }

    pub async fn serve(self, stop: CancellationToken) -> Result<(), GatewayError> {
        eprintln!("gateway-peer-auth={}", self.peer_auth.label());
        let serving = serve_accept_loop(self.listener, self.service, self.peer_auth, stop);
        tokio::pin!(serving);
        if let Some(settled) = self.directory_settled {
            eprintln!("gateway-listening socket={}", self.socket.path.display());
            tokio::select! {
                result=&mut serving=>return result,
                _=settled=>{}
            }
        }
        eprintln!("gateway-ready socket={}", self.socket.path.display());
        serving.await
    }
}

async fn serve_accept_loop<Source: SessionSource + 'static>(
    mut listener: impl UnixAccept,
    service: GatewayService<Source>,
    peer_auth: Arc<dyn LocalClientAuthenticator>,
    stop: CancellationToken,
) -> Result<(), GatewayError> {
    let service = Arc::new(service);
    let timer = ClockHyperTimer::new(service.clock().clone());
    let mut connections = JoinSet::new();
    let slots = Arc::new(Semaphore::new(MAX_CONCURRENT_GATEWAY_CONNECTIONS));
    let result = loop {
        tokio::select! {
            () = stop.cancelled() => break Ok(()),
            _ = connections.join_next(), if !connections.is_empty() => {}
            accepted = listener.accept_stream() => {
                let socket = match accepted {
                    Ok(connection) => connection,
                    Err(error) if transient_accept(&error) => {
                        eprintln!("gateway-accept-transient error={error}");
                        tokio::select! {
                            () = stop.cancelled() => break Ok(()),
                            () = sleep_for(service.clock().as_ref(),TRANSIENT_ACCEPT_BACKOFF) => continue,
                        }
                    }
                    Err(error) => break Err(error.into()),
                };
                let Ok(slot) = slots.clone().try_acquire_owned() else { continue };
                let service = service.clone();
                let peer_auth = peer_auth.clone();
                let timer = timer.clone();
                let connection_stop = stop.child_token();
                connections.spawn(async move {
                    let Some(_slot) = peer_auth.authenticate(
                        &socket, slot, service.clock().as_ref(), &connection_stop,
                    ).await else {
                        // A timed-out SecCode worker may still hold a duplicate fd.
                        if let Ok(peer) = socket.into_std() {
                            let _ = peer.shutdown(std::net::Shutdown::Both);
                        }
                        eprintln!("gateway-peer-refused");
                        return;
                    };
                    let service_stop = connection_stop.clone();
                    let mut http = http1::Builder::new();
                    http.timer(timer)
                        .header_read_timeout(Duration::from_secs(5))
                        .keep_alive(false);
                    let server = http.serve_connection(
                        TokioIo::new(socket),
                        service_fn(move |request| {
                            let service = service.clone();
                            let request_stop = service_stop.child_token();
                            async move {
                                Ok::<_, Infallible>(dispatch(request, service, request_stop).await)
                            }
                        }),
                    );
                    tokio::select! {
                        () = connection_stop.cancelled() => {}
                        _ = server => {}
                    }
                    connection_stop.cancel();
                });
            }
        }
    };
    stop.cancel();
    while connections.join_next().await.is_some() {}
    result
}

struct OwnedSocket {
    path: PathBuf,
    directory: OwnedFd,
    name: std::ffi::OsString,
    device: rustix::fs::Dev,
    inode: u64,
}

impl Drop for OwnedSocket {
    fn drop(&mut self) {
        if statat(&self.directory, &self.name, AtFlags::SYMLINK_NOFOLLOW).is_ok_and(|entry| {
            FileType::from_raw_mode(entry.st_mode) == FileType::Socket
                && entry.st_dev == self.device
                && entry.st_ino == self.inode
        }) {
            let _ = unlinkat(&self.directory, &self.name, AtFlags::empty());
        }
    }
}

async fn dispatch<Source: SessionSource + 'static>(
    request: Request<Incoming>,
    service: Arc<GatewayService<Source>>,
    cancellation: CancellationToken,
) -> GatewayResponse {
    // A request future dropped mid-read (the client went away) cancels its source reads.
    // An observation hands its token to the streaming body instead.
    let cancel_on_drop = cancellation.clone().drop_guard();
    let clock = service.clock();
    let (parts, body) = request.into_parts();
    if parts
        .headers
        .get(VERSION_HEADER)
        .and_then(|value| value.to_str().ok())
        != Some(WIRE_VERSION)
    {
        return refusal(EnvelopeCode::IncompatibleVersion);
    }
    if parts.method != Method::POST || parts.uri.path() != "/mcp" {
        return refusal(EnvelopeCode::InvalidFrame);
    }
    // Submit and bounded attachment appends may pass `REQUEST_BYTES` (a prompt of up to 4 MiB, M4);
    // every other request, and anything unreadable, stays refused past it.
    if parts
        .headers
        .get(hyper::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .is_some_and(|length| length > COMMAND_REQUEST_BYTES as u64)
    {
        return refusal(EnvelopeCode::FrameTooLarge);
    }
    let collected = tokio::select! {
        result=Limited::new(body,COMMAND_REQUEST_BYTES).collect()=>match result{
            Ok(body)=>body.to_bytes(),
            Err(error) if error.is::<http_body_util::LengthLimitError>()=>return refusal(EnvelopeCode::FrameTooLarge),
            Err(_)=>return refusal(EnvelopeCode::InvalidFrame),
        },
        () = agentstudio_gateway_core::ports::runtime_clock::sleep_for(clock.as_ref(),Duration::from_secs(5)) => return refusal(EnvelopeCode::InvalidFrame),
    };
    let parsed = serde_json::from_slice::<ToolRequest<Box<RawValue>>>(&collected);
    if collected.len() > REQUEST_BYTES
        && !parsed.as_ref().is_ok_and(|request| {
            request.params.name == SUBMIT_TOOL
                || (request.params.name
                    == agentstudio_gateway_contract::session_commands_ext_wire::ATTACHMENT_APPEND
                    && collected.len() <= REQUEST_BYTES + 4096)
        })
    {
        return refusal(EnvelopeCode::FrameTooLarge);
    }
    let Ok(request) = parsed else {
        return refusal(EnvelopeCode::InvalidFrame);
    };
    if request.jsonrpc != "2.0" || request.method != "tools/call" {
        return refusal(EnvelopeCode::InvalidFrame);
    }

    let ToolRequest { id, params, .. } = request;
    let accepts_event_stream = parts
        .headers
        .get(hyper::header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|value| {
            value
                .split(',')
                .any(|item| item.trim() == "text/event-stream")
        });
    let outcome = service
        .dispatch_with_observation_options(
            GatewayToolCall {
                id,
                tool_name: params.name,
                raw_arguments: params.arguments,
                raw_request_bytes: collected.len(),
                accepts_event_stream,
            },
            cancellation,
            parts
                .headers
                .get(agentstudio_gateway_contract::session_list_wire::DIRECTORY_HEADER)
                .is_some_and(|v| v == "1"),
            agentstudio_gateway_core::service::gateway_service::ObservationOptions {
                waiting_details: parts
                    .headers
                    .get(agentstudio_gateway_contract::observation_records::WAITING_HEADER)
                    .is_some_and(|v| v == "1"),
                turn_events: parts
                    .headers
                    .get(agentstudio_gateway_contract::observation_records::TURN_EVENTS_HEADER)
                    .is_some_and(|v| v == "1"),
            },
        )
        .await;
    if matches!(outcome, GatewayCallOutcome::Observation(_)) {
        cancel_on_drop.disarm();
    }
    into_http(outcome)
}

#[cfg(test)]
#[path = "unix_gateway_server_test.rs"]
mod tests;

#[cfg(test)]
#[path = "unix_gateway_limits_test.rs"]
mod limit_tests;

#[cfg(test)]
#[path = "source_guard_wire_test.rs"]
mod source_guard_wire_test;

#[cfg(test)]
#[path = "session_list_route_test.rs"]
mod session_list_route_test;

#[cfg(test)]
#[path = "session_focus_route_test.rs"]
mod session_focus_route_test;
