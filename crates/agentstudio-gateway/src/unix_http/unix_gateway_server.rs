use std::{
    convert::Infallible,
    io,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Method, Request, Response, StatusCode, body::Incoming, server::conn::http1, service::service_fn,
};
use hyper_util::rt::TokioIo;
use serde::Serialize;
use serde_json::value::RawValue;
use tokio::{net::UnixListener, task::JoinSet, time};
use tokio_util::sync::CancellationToken;

use agentstudio_gateway_contract::{
    local_gateway_wire::{
        EnvelopeCode, EnvelopeError, EnvelopeRefusal, REQUEST_BYTES, RESPONSE_BYTES, RequestId,
        TextContent, ToolRequest, ToolResponse, ToolResult, VERSION_HEADER, WIRE_VERSION,
    },
    session_contract::{EndpointRef, InspectArguments, ObserveArguments, SessionRef},
    session_focus_wire::SessionFocusArguments,
    session_list_wire::SessionListArguments,
    session_read_wire::{
        GatewayStatsArguments, ORDINARY_PAGE_MESSAGE_LIMIT, PageSelector, ReadPageArguments,
        SEARCH_HIT_LIMIT, SEARCH_OPEN_MESSAGE_LIMIT, SearchArguments, SearchScope,
    },
};

use super::{
    GatewayResponse,
    approval_routes::answer_approval_tool,
    observation_response::{ObservationLimits, encode_observation},
    observation_tap::tap_observation,
};
use crate::approvals::session_approval_source::SessionApprovalSource;
use crate::remote::central_session_list::{CentralListError, CentralSessionListSource};
use crate::session::{
    gateway_scope::GatewayScope,
    page_service::{PageService, ReadLimits},
    session_source::{SessionSource, SessionSourceError, SourceReadError},
};

#[derive(Debug, thiserror::Error)]
pub enum GatewayError {
    #[error("Gateway requires an owner-private socket directory")]
    PrivateDirectoryRequired,
    #[error("Gateway socket I/O: {0}")]
    SocketIo(#[from] io::Error),
}

pub struct GatewayServer<Source> {
    listener: UnixListener,
    socket: OwnedSocket,
    owner_uid: u32,
    source: Arc<Source>,
    pages: Arc<PageService<Source>>,
    scope: GatewayScope,
    /// Where `session_list` reads Central's list; without it the route is
    /// outside this gateway's scope.
    session_list: Option<Arc<dyn CentralSessionListSource>>,
    /// Where the approval tools list and answer; without it they answer `unavailable`.
    approvals: Option<Arc<dyn SessionApprovalSource>>,
}

impl<Source: SessionSource + 'static> GatewayServer<Source> {
    /// Lists and answers approvals through `approvals`, never over the link (R51).
    #[must_use]
    pub fn with_approval_source(mut self, approvals: impl SessionApprovalSource + 'static) -> Self {
        self.approvals = Some(Arc::new(approvals));
        self
    }

    /// Answers `session_list` from Central's list, never over the link (R38).
    #[must_use]
    pub fn with_central_session_list(
        mut self,
        list: impl CentralSessionListSource + 'static,
    ) -> Self {
        self.session_list = Some(Arc::new(list));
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

    async fn bind_scoped(
        socket_path: &Path,
        source: Source,
        scope: GatewayScope,
        read_limits: ReadLimits,
    ) -> Result<Self, GatewayError> {
        let directory = socket_path
            .parent()
            .ok_or(GatewayError::PrivateDirectoryRequired)?;
        let metadata = tokio::fs::symlink_metadata(directory).await?;
        if !socket_path.is_absolute()
            || !metadata.is_dir()
            || metadata.mode() & 0o777 != 0o700
            || metadata.uid() != rustix::process::geteuid().as_raw()
        {
            return Err(GatewayError::PrivateDirectoryRequired);
        }
        let listener = UnixListener::bind(socket_path)?;
        let metadata_socket = tokio::fs::symlink_metadata(socket_path).await?;
        let socket = OwnedSocket {
            path: socket_path.into(),
            device: metadata_socket.dev(),
            inode: metadata_socket.ino(),
        };
        tokio::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600)).await?;
        let source = Arc::new(source);
        Ok(Self {
            listener,
            socket,
            owner_uid: metadata.uid(),
            pages: Arc::new(PageService::new(source.clone(), read_limits)),
            source,
            scope,
            session_list: None,
            approvals: None,
        })
    }

    pub async fn serve(self, stop: CancellationToken) -> Result<(), GatewayError> {
        let mut connections = JoinSet::new();
        eprintln!("gateway-ready socket={}", self.socket.path.display());
        let result = loop {
            tokio::select! {
                () = stop.cancelled() => break Ok(()),
                _ = connections.join_next(), if !connections.is_empty() => {}
                accepted = self.listener.accept() => {
                    let (socket, _) = match accepted {
                        Ok(connection) => connection,
                        Err(error) => break Err(error.into()),
                    };
                    let allowed_peer = socket.peer_cred().is_ok_and(|peer| peer.uid() == self.owner_uid);
                    let source = self.source.clone();
                    let pages = self.pages.clone();
                    let scope = self.scope.clone();
                    let session_list = self.session_list.clone();
                    let approvals = self.approvals.clone();
                    let connection_stop = stop.child_token();
                    connections.spawn(async move {
                        let service_stop = connection_stop.clone();
                        let server = http1::Builder::new().keep_alive(false).serve_connection(
                            TokioIo::new(socket),
                            service_fn(move |request| {
                                let source = source.clone();
                                let pages = pages.clone();
                                let scope = scope.clone();
                                let session_list = session_list.clone();
                                let approvals = approvals.clone();
                                let request_stop = service_stop.child_token();
                                async move {
                                    let routes = Routes {
                                        source: &*source,
                                        pages: &pages,
                                        scope: &scope,
                                        session_list: session_list.as_deref(),
                                        approvals: approvals.as_deref(),
                                    };
                                    Ok::<_, Infallible>(dispatch(request, routes, allowed_peer, request_stop).await)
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
}

struct OwnedSocket {
    path: PathBuf,
    device: u64,
    inode: u64,
}

impl Drop for OwnedSocket {
    fn drop(&mut self) {
        if std::fs::symlink_metadata(&self.path).is_ok_and(|metadata| {
            metadata.file_type().is_socket()
                && metadata.dev() == self.device
                && metadata.ino() == self.inode
        }) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// What one request may reach: the source for inspect and observe, the one page/search path,
/// and Central's session list when this gateway reads one.
struct Routes<'routes, Source> {
    source: &'routes Source,
    pages: &'routes Arc<PageService<Source>>,
    scope: &'routes GatewayScope,
    session_list: Option<&'routes dyn CentralSessionListSource>,
    approvals: Option<&'routes dyn SessionApprovalSource>,
}

async fn dispatch<Source: SessionSource + 'static>(
    request: Request<Incoming>,
    routes: Routes<'_, Source>,
    allowed_peer: bool,
    cancellation: CancellationToken,
) -> GatewayResponse {
    // A request future dropped mid-read (the client went away) cancels its source reads.
    // An observation hands its token to the streaming body instead.
    let cancel_on_drop = cancellation.clone().drop_guard();
    let Routes {
        source,
        pages,
        scope,
        session_list,
        approvals,
    } = routes;
    let (parts, body) = request.into_parts();
    if parts
        .headers
        .get(VERSION_HEADER)
        .and_then(|value| value.to_str().ok())
        != Some(WIRE_VERSION)
    {
        return refusal(EnvelopeCode::IncompatibleVersion);
    }
    if !allowed_peer {
        return refusal(EnvelopeCode::ScopeDenied);
    }
    if parts.method != Method::POST || parts.uri.path() != "/mcp" {
        return refusal(EnvelopeCode::InvalidFrame);
    }
    if parts
        .headers
        .get(hyper::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .is_some_and(|length| length > REQUEST_BYTES as u64)
    {
        return refusal(EnvelopeCode::FrameTooLarge);
    }
    let collected = match time::timeout(
        Duration::from_secs(5),
        Limited::new(body, REQUEST_BYTES).collect(),
    )
    .await
    {
        Ok(Ok(body)) => body.to_bytes(),
        Ok(Err(error)) if error.is::<http_body_util::LengthLimitError>() => {
            return refusal(EnvelopeCode::FrameTooLarge);
        }
        _ => return refusal(EnvelopeCode::InvalidFrame),
    };
    let Ok(request) = serde_json::from_slice::<ToolRequest<Box<RawValue>>>(&collected) else {
        return refusal(EnvelopeCode::InvalidFrame);
    };
    if request.jsonrpc != "2.0" || request.method != "tools/call" {
        return refusal(EnvelopeCode::InvalidFrame);
    }

    let ToolRequest { id, params, .. } = request;
    match params.name.as_str() {
        "provider_session_inspect" => {
            let Ok(arguments) = serde_json::from_str::<InspectArguments>(params.arguments.get())
            else {
                return refusal(EnvelopeCode::InvalidFrame);
            };
            if !arguments.target.is_valid() || !scope.allows(&arguments.target) {
                return refusal(EnvelopeCode::ScopeDenied);
            }
            eprintln!("gateway-dispatch tool=provider_session_inspect request={id:?}");
            match source.inspect(arguments).await {
                Ok(result) => encode_tool_response(id, result, false),
                Err(error) => encode_source_error(id, error),
            }
        }
        "events_observe" => {
            let Ok(arguments) = serde_json::from_str::<ObserveArguments>(params.arguments.get())
            else {
                return refusal(EnvelopeCode::InvalidFrame);
            };
            if !arguments.target.is_valid() || !scope.allows(&arguments.target) {
                return refusal(EnvelopeCode::ScopeDenied);
            }
            if arguments.timeout_seconds == 0
                || !(1..=4096).contains(&arguments.max_events)
                || !(1..=RESPONSE_BYTES).contains(&arguments.max_bytes)
                || arguments.after_sequence.is_some()
                || arguments.epoch.is_some()
                || !parts
                    .headers
                    .get(hyper::header::ACCEPT)
                    .and_then(|value| value.to_str().ok())
                    .is_some_and(|value| {
                        value
                            .split(',')
                            .any(|item| item.trim() == "text/event-stream")
                    })
            {
                return refusal(EnvelopeCode::InvalidFrame);
            }
            let limits = ObservationLimits {
                max_events: arguments.max_events,
                max_bytes: arguments.max_bytes,
            };
            let target = arguments.target.clone();
            eprintln!("gateway-dispatch tool=events_observe request={id:?}");
            match source.observe(arguments, cancellation.clone()).await {
                Ok(observation) => {
                    cancel_on_drop.disarm();
                    let tapped =
                        tap_observation(observation, pages.cache().clone(), target.clone());
                    encode_observation(tapped, cancellation, id, target, limits)
                }
                Err(error) => encode_source_error(id, error),
            }
        }
        "session_read_page" => {
            let Ok(arguments) = serde_json::from_str::<ReadPageArguments>(params.arguments.get())
            else {
                return refusal(EnvelopeCode::InvalidFrame);
            };
            if !arguments.target.is_valid() || !scope.allows(&arguments.target) {
                return refusal(EnvelopeCode::ScopeDenied);
            }
            let message_ceiling = match arguments.selector {
                PageSelector::NewestThroughHit { .. } => SEARCH_OPEN_MESSAGE_LIMIT,
                _ => ORDINARY_PAGE_MESSAGE_LIMIT,
            };
            if !(1..=message_ceiling).contains(&arguments.message_limit) || arguments.max_bytes == 0
            {
                return refusal(EnvelopeCode::InvalidFrame);
            }
            eprintln!(
                "gateway-dispatch tool=session_read_page request={id:?} selector={:?} messages={}",
                arguments.selector, arguments.message_limit
            );
            match pages.read_page(arguments, cancellation).await {
                Ok(reply) => encode_tool_response(id, reply, false),
                Err(error) => encode_source_error(id, error),
            }
        }
        "session_search" => {
            let Ok(arguments) = serde_json::from_str::<SearchArguments>(params.arguments.get())
            else {
                return refusal(EnvelopeCode::InvalidFrame);
            };
            let SearchScope::Workspace { endpoint } = &arguments.scope;
            if endpoint != scope.endpoint() {
                return refusal(EnvelopeCode::ScopeDenied);
            }
            if !(1..=SEARCH_HIT_LIMIT).contains(&arguments.limit) {
                return refusal(EnvelopeCode::InvalidFrame);
            }
            eprintln!(
                "gateway-dispatch tool=session_search request={id:?} words={:?}",
                arguments.words.as_str()
            );
            match pages.search(arguments, scope, cancellation).await {
                Ok(reply) => encode_tool_response(id, reply, false),
                Err(error) => encode_source_error(id, error),
            }
        }
        "session_focus" => {
            let Ok(arguments) =
                serde_json::from_str::<SessionFocusArguments>(params.arguments.get())
            else {
                return refusal(EnvelopeCode::InvalidFrame);
            };
            if !arguments.target.is_valid() || !scope.allows(&arguments.target) {
                return refusal(EnvelopeCode::ScopeDenied);
            }
            // Switch numbers count from 1: a 0 is no switch the screen made.
            if arguments.switch_number == 0 {
                return refusal(EnvelopeCode::InvalidFrame);
            }
            eprintln!(
                "gateway-dispatch tool=session_focus request={id:?} switch={}",
                arguments.switch_number
            );
            match source
                .switch_focus(arguments.target, arguments.switch_number)
                .await
            {
                Ok(result) => encode_tool_response(id, result, false),
                Err(error) => encode_source_error(id, error),
            }
        }
        "session_list" => {
            let Ok(arguments) =
                serde_json::from_str::<SessionListArguments>(params.arguments.get())
            else {
                return refusal(EnvelopeCode::InvalidFrame);
            };
            let Some(session_list) = session_list else {
                return refusal(EnvelopeCode::ScopeDenied);
            };
            match session_list
                .list(arguments.title_filter.as_ref(), cancellation)
                .await
            {
                Ok(reply) => encode_tool_response(id, reply, false),
                Err(CentralListError::Cancelled) => {
                    encode_source_error(id, SourceReadError::Cancelled)
                }
                Err(_) => encode_source_error(id, SessionSourceError::Unavailable),
            }
        }
        tool @ ("session_approvals_list" | "approval_decide") => {
            let arguments = params.arguments.get();
            answer_approval_tool(tool, arguments, scope, approvals, id, cancellation).await
        }
        "gateway_stats" => {
            if serde_json::from_str::<GatewayStatsArguments>(params.arguments.get()).is_err() {
                return refusal(EnvelopeCode::InvalidFrame);
            }
            encode_tool_response(id, pages.counters(), false)
        }
        _ => refusal(EnvelopeCode::ScopeDenied),
    }
}

fn encode_source_error(id: RequestId, error: impl Into<SourceReadError>) -> GatewayResponse {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct ToolFailure<'message> {
        mcp_result: &'static str,
        kind: &'static str,
        message: &'message str,
    }
    let error = error.into();
    let kind = match error {
        SourceReadError::Source(SessionSourceError::Denied) => "notFound",
        SourceReadError::Source(SessionSourceError::Unavailable) => "unavailable",
        SourceReadError::Cancelled => "cancelled",
    };
    encode_tool_response(
        id,
        ToolFailure {
            mcp_result: "error",
            kind,
            message: &error.to_string(),
        },
        true,
    )
}

pub(super) fn encode_tool_response<T: Serialize>(
    id: RequestId,
    value: T,
    is_error: bool,
) -> GatewayResponse {
    let Ok(text) = serde_json::to_string(&value) else {
        return refusal(EnvelopeCode::Unavailable);
    };
    let response = ToolResponse {
        jsonrpc: "2.0",
        id,
        result: ToolResult {
            content: [TextContent { kind: "text", text }],
            structured_content: value,
            is_error,
        },
    };
    match serde_json::to_vec(&response) {
        Ok(body) if body.len() <= RESPONSE_BYTES => json_body(StatusCode::OK, body),
        Ok(_) => refusal(EnvelopeCode::FrameTooLarge),
        Err(_) => refusal(EnvelopeCode::Unavailable),
    }
}

pub(super) fn refusal(code: EnvelopeCode) -> GatewayResponse {
    let (status, message) = match code {
        EnvelopeCode::IncompatibleVersion => (
            StatusCode::UPGRADE_REQUIRED,
            "Unsupported AgentStudio-Wire-Version",
        ),
        EnvelopeCode::InvalidFrame => (StatusCode::BAD_REQUEST, "Invalid Gateway request frame"),
        EnvelopeCode::ScopeDenied => (
            StatusCode::FORBIDDEN,
            "Gateway request is outside attachment scope",
        ),
        EnvelopeCode::FrameTooLarge => (
            StatusCode::PAYLOAD_TOO_LARGE,
            "Gateway frame exceeds its byte limit",
        ),
        EnvelopeCode::ProtocolError => (
            StatusCode::BAD_GATEWAY,
            "Gateway source violated the 512 KiB item frame protocol limit",
        ),
        EnvelopeCode::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "Gateway is unavailable"),
    };
    let supported_versions =
        matches!(code, EnvelopeCode::IncompatibleVersion).then_some([WIRE_VERSION]);
    let content = EnvelopeRefusal {
        envelope_error: EnvelopeError {
            code,
            message,
            supported_versions,
        },
    };
    json_body(status, serde_json::to_vec(&content).unwrap_or_default())
}

fn json_body(status: StatusCode, body: Vec<u8>) -> GatewayResponse {
    let mut response = Response::new(Full::new(Bytes::from(body)).boxed_unsync());
    *response.status_mut() = status;
    response.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        hyper::header::HeaderValue::from_static("application/json"),
    );
    response
}

#[cfg(test)]
#[path = "unix_gateway_server_test.rs"]
mod tests;

#[cfg(test)]
#[path = "source_guard_wire_test.rs"]
mod source_guard_wire_test;

#[cfg(test)]
#[path = "session_list_route_test.rs"]
mod session_list_route_test;

#[cfg(test)]
#[path = "session_focus_route_test.rs"]
mod session_focus_route_test;
