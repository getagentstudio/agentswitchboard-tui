//! Central's two WebSocket routes for one CLI run, speaking `central-link-protocol`'s real
//! frames on loopback (`sessions/DEL-22`, `sessions/DEL-23`):
//!
//! - `/v1/organizations/{org}/link`, the daemon's Machine-Link: the upgrade must carry
//!   `Authorization: Bearer <machine token>` and no `Origin`. On `SubscribeTicketAuthority`
//!   it sends one snapshot chunk (Central's ticket signing key and every floor of
//!   `Central::fence`), then `RevocationSyncReady` (held back while `hold_ready` is set), then
//!   each change the case pushes, numbered from 1.
//! - `/v1/organizations/{org}/ws/cli`, the gateway's Person-Link: the upgrade must carry
//!   `Sec-WebSocket-Protocol: switchboard.v1, bearer.<jwt>` and no `Authorization` or
//!   `Origin`; the 101 names `switchboard.v1`. It answers `listPersonSessions` from the fake
//!   Router's sessions and `issueMachineCapabilityTicket` with a real ML-DSA-65 ticket signed
//!   by `Central`.
//!
//! An upgrade that breaks its route's rule is refused with 401 and counted.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use central_link_protocol::person_link_rpc::{
    IssueMachineCapabilityTicketResult, IssueMachineCapabilityTicketRpc,
    IssuedMachineCapabilityTicket, ListPersonSessionsRpc, PersonSessionCursor, PersonSessionPage,
};
use central_link_protocol::ticket_authority_feed::{
    AuthorityDelta, AuthorityFloor, PublishedKeyState, PublishedTicketKey, RevocationPush,
    RevocationSyncChunk, RevocationSyncReady,
};
use central_link_protocol::{
    CentralCall, CentralCallReply, CentralLinkRpc, DataFrame, FrameDirection, LinkFrame,
    TypedCallResult, decode_text, encode_text,
};
use futures_util::{SinkExt as _, StreamExt as _};
use hyper::StatusCode;
use hyper::header::{AUTHORIZATION, HeaderValue, ORIGIN, SEC_WEBSOCKET_PROTOCOL};
use serde_json::json;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};

use crate::central_ticket_fixture::{Central, TICKET_TTL_MS, UTC_START_MS, workspace};
use crate::fake_router_sessions::FakeSession;

#[cfg(feature = "staged-bearer-file")]
#[path = "person_feed_fixture.rs"]
pub mod person_feed_fixture;

pub const MACHINE_TOKEN: &str = "fixture-machine-token.Zq7";
pub const PERSON_BEARER: &str = "eyJmaXh0dXJlIjoxfQ.eyJwZXJzb24iOjB9.c2lnbmF0dXJl";

pub const MACHINE_TOKEN_V2: &str = "fixture-machine-token.Nx8";
pub const PERSON_BEARER_V2: &str = "eyJmaXh0dXJlIjoyfQ.eyJwZXJzb24iOjB9.c2lnbmF0dXJl";

#[derive(Clone, Copy)]
struct Credentials {
    machine: &'static str,
    person: &'static str,
}

/// What Central keeps and has seen.
#[derive(Default)]
pub struct CentralRecord {
    #[cfg(feature = "staged-bearer-file")]
    pub authority: person_feed_fixture::AuthorityRecord,
    hold_list: Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>,
    pub sessions: Vec<FakeSession>,
    pub page_size: Option<usize>,
    pub refused_upgrades: usize,
    pub person_upgrades: usize,
    pub sync_ids: Vec<String>,
    pub list_calls: usize,
    pub ticket_calls: usize,
    /// Every ticket Central issued, as the text the gateway presents.
    pub issued_tokens: Vec<String>,
    /// The membership epoch Central's next tickets capture.
    pub ticket_epoch: u64,
}

enum Route {
    #[cfg(feature = "staged-bearer-file")]
    Authority,
    Machine,
    Person,
    Refused,
}

pub struct CentralLinkFixture {
    pub address: SocketAddr,
    pub record: Arc<Mutex<CentralRecord>>,
    pushes: mpsc::UnboundedSender<AuthorityDelta>,
    credentials: watch::Sender<Credentials>,
    release_ready: watch::Sender<bool>,
    #[cfg(feature = "staged-bearer-file")]
    pub close_feed: watch::Sender<u16>,
    accepting: tokio::task::JoinHandle<()>,
}

impl Drop for CentralLinkFixture {
    fn drop(&mut self) {
        self.accepting.abort();
    }
}

impl CentralLinkFixture {
    /// Signal when the next list owns the socket and wait for the test to release its reply.
    pub fn hold_next_list(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (entered, waiting) = oneshot::channel();
        let (release, released) = oneshot::channel();
        self.record.lock().unwrap().hold_list = Some((entered, released));
        (waiting, release)
    }

    /// Serves both routes; `hold_ready` withholds `RevocationSyncReady` until released.
    pub async fn start(
        central: Arc<Central>,
        sessions: Vec<FakeSession>,
        hold_ready: bool,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let record = Arc::new(Mutex::new(CentralRecord {
            sessions,
            ticket_epoch: 1,
            ..CentralRecord::default()
        }));
        let (pushes, push_queue) = mpsc::unbounded_channel();
        let push_queue = Arc::new(tokio::sync::Mutex::new(push_queue));
        let (release_ready, ready_released) = watch::channel(!hold_ready);
        let (credentials, accepted) = watch::channel(Credentials {
            machine: MACHINE_TOKEN,
            person: PERSON_BEARER,
        });
        #[cfg(feature = "staged-bearer-file")]
        let (close_feed, closed) = watch::channel(0);
        let served = Served {
            #[cfg(feature = "staged-bearer-file")]
            closed,
            accepted,
            central,
            record: record.clone(),
            push_queue,
            ready_released,
        };
        let accepting = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(served.clone().serve(stream));
            }
        });
        Self {
            address,
            record,
            pushes,
            credentials,
            release_ready,
            accepting,
            #[cfg(feature = "staged-bearer-file")]
            close_feed,
        }
    }

    pub fn machine_link_url(&self, central: &Central) -> String {
        format!(
            "ws://{}/v1/organizations/{}/link",
            self.address, central.organization
        )
    }

    pub fn person_link_url(&self, central: &Central) -> String {
        format!(
            "ws://{}/v1/organizations/{}/ws/cli",
            self.address, central.organization
        )
    }

    /// Lets the held `RevocationSyncReady` go.
    pub fn release_ready(&self) {
        self.release_ready.send_replace(true);
    }

    /// Revoke both credentials for new upgrades and end the active Machine-Link.
    pub fn rotate_credentials(&self) {
        self.credentials.send_replace(Credentials {
            machine: MACHINE_TOKEN_V2,
            person: PERSON_BEARER_V2,
        });
    }

    /// Pushes one committed change to the daemon's live sync session.
    pub fn push(&self, delta: AuthorityDelta) {
        self.pushes.send(delta).unwrap();
    }

    /// Central's next tickets capture `epoch` for the person's membership.
    pub fn issue_at_epoch(&self, epoch: u64) {
        self.record.lock().unwrap().ticket_epoch = epoch;
    }
}

#[derive(Clone)]
struct Served {
    #[cfg(feature = "staged-bearer-file")]
    closed: watch::Receiver<u16>,
    accepted: watch::Receiver<Credentials>,
    central: Arc<Central>,
    record: Arc<Mutex<CentralRecord>>,
    push_queue: Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<AuthorityDelta>>>,
    ready_released: watch::Receiver<bool>,
}

fn ids<T: std::str::FromStr>(text: impl ToString) -> T
where
    T::Err: std::fmt::Debug,
{
    text.to_string().parse().unwrap()
}

/// Reads the route the gate admits, or refuses the upgrade.
#[expect(
    clippy::result_large_err,
    reason = "tungstenite's handshake callback fixes this signature"
)]
fn gate(
    request: &Request,
    mut response: Response,
    route: &mut Route,
    credentials: Credentials,
) -> Result<Response, ErrorResponse> {
    let path = request.uri().path();
    let values = |name: &str| request.headers().get_all(name).iter().count();
    let header = |name: &str| {
        request
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
    };
    let machine_bearer = format!("Bearer {}", credentials.machine);
    let person_protocols = format!("switchboard.v1, bearer.{}", credentials.person);
    *route = if path.ends_with("/link")
        && values(ORIGIN.as_str()) == 0
        && header(AUTHORIZATION.as_str()) == Some(machine_bearer.as_str())
    {
        Route::Machine
    } else if path.ends_with("/ws/cli")
        && values(ORIGIN.as_str()) == 0
        && values(AUTHORIZATION.as_str()) == 0
        && values("dpop") == 0
        && header(SEC_WEBSOCKET_PROTOCOL.as_str()) == Some(person_protocols.as_str())
    {
        response.headers_mut().insert(
            SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_static("switchboard.v1"),
        );
        Route::Person
    } else {
        Route::Refused
    };
    if matches!(route, Route::Refused) {
        let mut refusal = ErrorResponse::new(None);
        *refusal.status_mut() = StatusCode::UNAUTHORIZED;
        return Err(refusal);
    }
    Ok(response)
}

impl Served {
    async fn serve(mut self, stream: TcpStream) {
        let mut route = Route::Refused;
        #[expect(
            clippy::result_large_err,
            reason = "tungstenite's handshake callback fixes this signature"
        )]
        let callback = |request: &Request, response: Response| {
            #[cfg(feature = "staged-bearer-file")]
            if let Some(result) = self
                .record
                .lock()
                .unwrap()
                .authority
                .gate(request, &mut route)
            {
                result?;
                let mut response = response;
                response.headers_mut().insert(
                    SEC_WEBSOCKET_PROTOCOL,
                    HeaderValue::from_static("switchboard.v1"),
                );
                return Ok(response);
            }
            gate(
                request,
                response,
                &mut route,
                *self.accepted.borrow_and_update(),
            )
        };
        let accepted = tokio_tungstenite::accept_hdr_async(stream, callback).await;
        let Ok(socket) = accepted else {
            self.record.lock().unwrap().refused_upgrades += 1;
            return;
        };
        match route {
            #[cfg(feature = "staged-bearer-file")]
            Route::Authority => self.serve_feed(socket, true).await,
            Route::Machine => self.serve_feed(socket, false).await,
            Route::Person => {
                self.record.lock().unwrap().person_upgrades += 1;
                self.serve_calls(socket).await;
            }
            Route::Refused => {}
        }
    }

    fn snapshot(&self, sync_id: &str) -> RevocationSyncChunk {
        let fence = self.central.fence(1);
        let mut floors = vec![AuthorityFloor::Organization {
            revision: 1,
            admits: true,
        }];
        floors.extend(fence.person_revisions.iter().map(|(person, revision)| {
            AuthorityFloor::Person {
                person_id: ids(person),
                revision: *revision,
                admits: true,
            }
        }));
        floors.extend(
            fence
                .workspace_auth_epochs
                .iter()
                .map(|((person, workspace), epoch)| AuthorityFloor::Membership {
                    person_id: ids(person),
                    workspace_id: ids(workspace),
                    workspace_auth_epoch: *epoch,
                    reads_sessions: true,
                }),
        );
        floors.extend(
            fence
                .allowance_generations
                .iter()
                .map(|(workspace, generation)| AuthorityFloor::Allowance {
                    workspace_id: ids(workspace),
                    allowance_generation: *generation,
                    active: true,
                }),
        );
        RevocationSyncChunk {
            sync_id: ids(sync_id),
            snapshot_seq: 1,
            chunk_index: 0,
            is_last_chunk: true,
            ticket_keys: vec![PublishedTicketKey {
                kid: ids(self.central.kid),
                lifecycle: PublishedKeyState::Active,
                public_key: base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .encode(self.central.signing_public_key()),
            }],
            floors,
        }
    }

    async fn serve_feed(mut self, mut socket: WebSocketStream<TcpStream>, person: bool) {
        #[cfg(not(feature = "staged-bearer-file"))]
        assert!(!person);
        let Some(Ok(first)) = socket.next().await else {
            return;
        };
        let Ok(LinkFrame::Data(DataFrame::SubscribeTicketAuthority(subscribe))) =
            decode_text(first.to_text().unwrap_or(""), FrameDirection::ToCentral)
        else {
            return;
        };
        assert_eq!(
            subscribe.target_machine_id.as_str(),
            self.central.machine_text()
        );
        let sync_id = subscribe.sync_id.as_str().to_owned();
        self.record.lock().unwrap().sync_ids.push(sync_id.clone());
        #[cfg(feature = "staged-bearer-file")]
        if person && std::mem::take(&mut self.record.lock().unwrap().authority.reject_next) {
            use tokio_tungstenite::tungstenite::protocol::CloseFrame;
            let _ = socket
                .close(Some(CloseFrame {
                    code: 1008.into(),
                    reason: "fixture".into(),
                }))
                .await;
            return;
        }
        let snapshot = self.snapshot(&sync_id);
        #[cfg(feature = "staged-bearer-file")]
        let snapshot = if person {
            self.closed.borrow_and_update();
            let mut record = self.record.lock().unwrap();
            record.authority.scope(snapshot, &self.central)
        } else {
            snapshot
        };
        send(&mut socket, DataFrame::RevocationSyncChunk(snapshot)).await;
        let released = self
            .ready_released
            .wait_for(|released| *released)
            .await
            .is_ok();
        if !released {
            return;
        }
        let ready = RevocationSyncReady {
            sync_id: ids(&sync_id),
            last_stream_seq: 0,
            ready_durable_seq: 1,
        };
        send(&mut socket, DataFrame::RevocationSyncReady(ready)).await;
        let mut queue = self.push_queue.lock().await;
        #[cfg(feature = "staged-bearer-file")]
        let mut closed = self.closed.clone();
        let mut stream_seq = 0;
        loop {
            tokio::select! {
                code = async {
                    #[cfg(feature="staged-bearer-file")]
                    if person && closed.changed().await.is_ok(){return *closed.borrow_and_update()}
                    std::future::pending::<u16>().await
                } => {
                    use tokio_tungstenite::tungstenite::protocol::CloseFrame;
                    let _=socket.close(Some(CloseFrame{code:code.into(),reason:"fixture".into()})).await;
                    return;
                }
                _ = self.accepted.changed() => {
                    let _ = socket.close(None).await;
                    return;
                }
                delta = queue.recv() => {
                    let Some(delta) = delta else { return };
                    stream_seq += 1;
                    let push = RevocationPush { sync_id: ids(&sync_id), stream_seq, delta };
                    send(&mut socket, DataFrame::RevocationPush(push)).await;
                }
                message = socket.next() => match message {
                    Some(Ok(Message::Text(text))) if text.as_str() == "ping" => {
                        let _ = socket.send(Message::text("pong")).await;
                    }
                    Some(Ok(_)) => {}
                    None | Some(Err(_)) => return,
                },
            }
        }
    }

    async fn serve_calls(self, mut socket: WebSocketStream<TcpStream>) {
        while let Some(Ok(message)) = socket.next().await {
            let Ok(LinkFrame::Data(DataFrame::CallCentral {
                correlation_id,
                request,
            })) = decode_text(message.to_text().unwrap_or(""), FrameDirection::ToCentral)
            else {
                continue;
            };
            if matches!(request.as_ref(), CentralCall::ListPersonSessions(_)) {
                let hold = self.record.lock().unwrap().hold_list.take();
                if let Some((entered, release)) = hold {
                    let _ = entered.send(());
                    let _ = release.await;
                }
            }
            let result = Box::new(TypedCallResult::Answered {
                reply: self.answer(&request),
            });
            let reply = LinkFrame::Data(DataFrame::CentralCallReply {
                correlation_id,
                result,
            });
            let text = encode_text(&reply, FrameDirection::ToRouter).unwrap();
            if socket.send(Message::text(text)).await.is_err() {
                return;
            }
        }
    }

    fn answer(&self, request: &CentralCall) -> CentralCallReply {
        let mut record = self.record.lock().unwrap();
        match request {
            CentralCall::ListPersonSessions(envelope) => {
                record.list_calls += 1;
                let filter = envelope
                    .body
                    .title_contains
                    .as_ref()
                    .map(|title| title.as_str());
                // Central lists only sessions registered in a workspace.
                let sessions: Vec<_> = (0_u16..)
                    .zip(record.sessions.iter())
                    .filter_map(|(index, session)| {
                        let title = listed_title(&session.session_id);
                        let readable = filter.is_none_or(|words| {
                            title.to_ascii_lowercase().contains(&words.to_ascii_lowercase())
                        });
                        readable.then_some((index, session, session.workspace?, title))
                    })
                    .map(|(index, session, workspace_id, title)| {
                        json!({
                            "centralSessionId": crate::central_ticket_fixture::v7_text(0xc5, index),
                            "readAddress": { "machineId": self.central.machine_text(), "sessionId": session.session_id },
                            "attachmentGeneration": 1,
                            "workspaceId": workspace_id.to_string(),
                            "agentProgram": "claude",
                            "title": title,
                            "sessionState": "active",
                            "registeredAt": "2026-12-10T00:00:00.000Z",
                            "settledAt": null,
                        })
                    })
                    .collect();
                let mut page: PersonSessionPage =
                    serde_json::from_value(json!({ "sessions": sessions, "next": null })).unwrap();
                if let Some(cursor) = &envelope.body.after {
                    let index = page
                        .sessions
                        .iter()
                        .position(|row| {
                            row.central_session_id == cursor.central_session_id
                                && row.registered_at == cursor.registered_at
                        })
                        .expect("cursor must name the last session of the previous page");
                    page.sessions.drain(..=index);
                }
                if let Some(limit) = record.page_size
                    && page.sessions.len() > limit
                {
                    page.sessions.truncate(limit);
                    let last = page.sessions.last().unwrap();
                    page.next = Some(PersonSessionCursor {
                        registered_at: last.registered_at.clone(),
                        central_session_id: last.central_session_id.clone(),
                    });
                }
                ListPersonSessionsRpc::reply(fleet_rpc_envelope(envelope.target.clone(), page))
            }
            CentralCall::IssueMachineCapabilityTicket(envelope) => {
                assert_eq!(
                    envelope.body.machine_id.as_str(),
                    self.central.machine_text()
                );
                record.ticket_calls += 1;
                // Each ticket one millisecond after the last, so each has its own id.
                let issued_at = UTC_START_MS + u64::try_from(record.ticket_calls).unwrap();
                let ticket =
                    self.central
                        .ticket_at_epoch(&[workspace(0)], issued_at, record.ticket_epoch);
                let token = String::from_utf8(ticket.as_bytes().to_vec()).unwrap();
                record.issued_tokens.push(token.clone());
                let body = IssueMachineCapabilityTicketResult::Issued {
                    ticket: IssuedMachineCapabilityTicket {
                        token,
                        kid: ids(self.central.kid),
                        expires_at_ms: issued_at + TICKET_TTL_MS,
                        workspace_ids: vec![ids(workspace(0))],
                    },
                };
                IssueMachineCapabilityTicketRpc::reply(fleet_rpc_envelope(
                    envelope.target.clone(),
                    body,
                ))
            }
            other => panic!("the gateway made a call this run does not answer: {other:?}"),
        }
    }
}

fn fleet_rpc_envelope<Target, Body>(
    target: Target,
    body: Body,
) -> fleet_rpc::Envelope<Target, Body> {
    fleet_rpc::Envelope { target, body }
}

/// The title Central lists for each session.
fn listed_title(session_id: &str) -> String {
    match session_id {
        crate::live_link_scene::FORTY => "parser fix".to_owned(),
        crate::live_link_scene::QUIET => "release notes".to_owned(),
        other => other.to_owned(),
    }
}

async fn send(socket: &mut WebSocketStream<TcpStream>, frame: DataFrame) {
    let text = encode_text(&LinkFrame::Data(frame), FrameDirection::ToRouter).unwrap();
    let _ = socket.send(Message::text(text)).await;
}
