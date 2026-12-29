//! Central's session list on plain HTTP (R38, M18): the named stand-in for
//! `sessions/DEL-22`'s live list (A24). It serves `GET /v1/sessions` with an
//! optional title filter and counts every request it gets, so a case can say
//! how many Central calls a read made (R2: none).

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use agentstudio_gateway_contract::session_list_wire::{ListedSession, SessionListReply};
use bytes::Bytes;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

/// Central's list on loopback.
pub struct CentralListFixture {
    pub address: SocketAddr,
    calls: Arc<AtomicU64>,
    queries: Arc<Mutex<Vec<String>>>,
    accept: JoinHandle<()>,
}

impl Drop for CentralListFixture {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

impl CentralListFixture {
    pub async fn start(sessions: Vec<ListedSession>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let calls = Arc::new(AtomicU64::new(0));
        let queries = Arc::new(Mutex::new(Vec::new()));
        let sessions = Arc::new(sessions);
        let accept = tokio::spawn({
            let calls = calls.clone();
            let queries = queries.clone();
            async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let calls = calls.clone();
                    let queries = queries.clone();
                    let sessions = sessions.clone();
                    tokio::spawn(async move {
                        let service = service_fn(move |request: Request<Incoming>| {
                            calls.fetch_add(1, Ordering::SeqCst);
                            let query = request.uri().query().unwrap_or("").to_owned();
                            queries.lock().unwrap().push(query.clone());
                            let reply = listed(&sessions, &query);
                            async move {
                                Ok::<_, Infallible>(Response::new(Full::new(Bytes::from(reply))))
                            }
                        });
                        let _ = http1::Builder::new()
                            .serve_connection(TokioIo::new(stream), service)
                            .await;
                    });
                }
            }
        });
        Self {
            address,
            calls,
            queries,
            accept,
        }
    }

    /// Requests Central has answered.
    pub fn calls(&self) -> u64 {
        self.calls.load(Ordering::SeqCst)
    }

    /// The query of every request, in order.
    pub fn queries(&self) -> Vec<String> {
        self.queries.lock().unwrap().clone()
    }
}

/// The list Central answers for `query`: every session whose title holds the
/// `title` words, or all of them.
fn listed(sessions: &[ListedSession], query: &str) -> String {
    let title = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("title="))
        .map(percent_decode);
    let sessions = sessions
        .iter()
        .filter(|session| {
            title
                .as_deref()
                .is_none_or(|words| session.title.contains(words))
        })
        .cloned()
        .collect();
    serde_json::to_string(&SessionListReply {
        machines: None,
        workspaces: None,
        sessions,
        partial: false,
        workspace_filter_applied: None,
    })
    .unwrap()
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'%' && index + 3 <= bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap();
            decoded.push(u8::from_str_radix(hex, 16).unwrap());
            index += 3;
        } else {
            decoded.push(byte);
            index += 1;
        }
    }
    String::from_utf8(decoded).unwrap()
}
