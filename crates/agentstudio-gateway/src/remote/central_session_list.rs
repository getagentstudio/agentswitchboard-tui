//! Asking Central for the session list (R38, M18), answered without the link, so no listing
//! message ever crosses it. `CentralSessionListSource` is what `session_list` reads; two
//! sources implement it: Central's Person-Link call `listPersonSessions` (`sessions/DEL-22`,
//! `central_person_link`) and, below, the plain HTTP stand-in.
//!
//! Named stand-in (A24): `CentralSessionListClient` reads `GET /v1/sessions?title=...` with
//! this repository's own reply (`SessionListReply`), for the runs that predate DEL-22.

use std::net::SocketAddr;

use bytes::Bytes;
use futures_util::future::BoxFuture;
use http_body_util::{BodyExt, Empty, Limited};
use hyper::{Request, header};
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;

use agentstudio_gateway_contract::session_list_wire::{SessionListReply, TitleFilter};

/// Where `session_list` reads Central's list.
pub trait CentralSessionListSource: Send + Sync {
    /// The sessions Central lists for this gateway's reader, narrowed by `filter` on
    /// Central's side, or why not.
    fn list<'call>(
        &'call self,
        filter: Option<&'call TitleFilter>,
        cancellation: CancellationToken,
    ) -> BoxFuture<'call, Result<SessionListReply, CentralListError>>;
}

/// Central's session list path on the stand-in.
pub const CENTRAL_SESSION_LIST_PATH: &str = "/v1/sessions";
/// The largest list reply the gateway reads.
pub const MAX_SESSION_LIST_BYTES: usize = 1024 * 1024;

/// Why the list could not be read.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CentralListError {
    #[error("Central could not be reached: {0}")]
    Unreachable(String),
    #[error("Central answered HTTP {0}")]
    HttpStatus(u16),
    #[error("Central's list could not be read")]
    MalformedReply,
    #[error("the list read was cancelled")]
    Cancelled,
    #[error("Central refused the list call ({0})")]
    Refused(&'static str),
}

/// Reads the session list from Central at one address.
#[derive(Clone, Debug)]
pub struct CentralSessionListClient {
    address: SocketAddr,
    routes: Option<(crate::session::gateway_scope::SessionRoutes, String)>,
}

impl CentralSessionListClient {
    pub fn new(address: SocketAddr) -> Self {
        Self {
            address,
            routes: None,
        }
    }

    pub(crate) fn with_routes(
        mut self,
        routes: crate::session::gateway_scope::SessionRoutes,
        machine: String,
    ) -> Self {
        self.routes = Some((routes, machine));
        self
    }

    /// The sessions Central lists, narrowed by `filter` on Central's side.
    pub async fn list(
        &self,
        filter: Option<&TitleFilter>,
        cancellation: CancellationToken,
    ) -> Result<SessionListReply, CentralListError> {
        tokio::select! {
            () = cancellation.cancelled() => Err(CentralListError::Cancelled),
            reply = self.read(filter) => reply,
        }
    }

    async fn read(
        &self,
        filter: Option<&TitleFilter>,
    ) -> Result<SessionListReply, CentralListError> {
        let stream = TcpStream::connect(self.address)
            .await
            .map_err(|error| CentralListError::Unreachable(error.to_string()))?;
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|error| CentralListError::Unreachable(error.to_string()))?;
        // Dropping this read, as a cancelled `list` does, closes the
        // connection at once rather than leaving it open until Central answers.
        let _driver = ConnectionDriver(tokio::spawn(async move {
            let _closed = connection.await;
        }));
        async {
            let request = Request::get(list_path(filter))
                .header(header::HOST, self.address.to_string())
                .header(header::ACCEPT, "application/json")
                .body(Empty::<Bytes>::new())
                .map_err(|_| CentralListError::MalformedReply)?;
            let response = sender
                .send_request(request)
                .await
                .map_err(|error| CentralListError::Unreachable(error.to_string()))?;
            if !response.status().is_success() {
                return Err(CentralListError::HttpStatus(response.status().as_u16()));
            }
            let body = Limited::new(response.into_body(), MAX_SESSION_LIST_BYTES)
                .collect()
                .await
                .map_err(|_| CentralListError::MalformedReply)?
                .to_bytes();
            let mut reply: SessionListReply =
                serde_json::from_slice(&body).map_err(|_| CentralListError::MalformedReply)?;
            if let Some((routes, machine)) = &self.routes {
                reply.sessions.retain_mut(|row| {
                    if &row.machine_id != machine {
                        return false;
                    }
                    let route = routes.endpoint_for(&row.session_id);
                    if row.endpoint.is_some() && row.endpoint != route {
                        return false;
                    }
                    row.endpoint = route;
                    true
                });
            }
            Ok(reply)
        }
        .await
    }
}

impl CentralSessionListSource for CentralSessionListClient {
    fn list<'call>(
        &'call self,
        filter: Option<&'call TitleFilter>,
        cancellation: CancellationToken,
    ) -> BoxFuture<'call, Result<SessionListReply, CentralListError>> {
        Box::pin(CentralSessionListClient::list(self, filter, cancellation))
    }
}

/// A list read's connection driver, stopped when the read ends or is dropped.
struct ConnectionDriver(tokio::task::JoinHandle<()>);

impl Drop for ConnectionDriver {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The list path, with the title filter as a percent-encoded query.
pub fn list_path(filter: Option<&TitleFilter>) -> String {
    match filter {
        None => CENTRAL_SESSION_LIST_PATH.to_owned(),
        Some(filter) => format!(
            "{CENTRAL_SESSION_LIST_PATH}?title={}",
            percent_encode(filter.as_str())
        ),
    }
}

/// Percent-encodes every byte but RFC 3986's unreserved characters.
fn percent_encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

#[cfg(test)]
#[path = "central_session_list_test.rs"]
mod tests;
