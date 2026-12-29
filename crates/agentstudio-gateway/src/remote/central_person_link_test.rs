#![cfg(feature = "staged-authority")]
//! The Person-Link client against a real WebSocket on loopback speaking Central's frames: the
//! upgrade carries the bearer only in `Sec-WebSocket-Protocol`, a 101 that does not name
//! `switchboard.v1` is refused, each call is answered by its own correlation id, a refused
//! ticket is typed, and a socket Central closed while idle costs no call. The fake Central
//! here is shared with the refresh loop's tests.

use std::sync::Mutex as StdMutex;

use agentstudio_link_quiche::{ManualLinkClock, TokioLinkClock, UNREAD_UNIX_ORIGIN_MS};
use central_link_protocol::person_link_rpc::{IssuedMachineCapabilityTicket, PersonSessionPage};
use hyper::header::{AUTHORIZATION, HeaderValue, ORIGIN};
use serde_json::json;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};

use super::*;
use crate::remote::person_link_settings::{PersonBearerToken, PersonLinkUrl};
use crate::remote::person_link_settings::{
    PersonLinkSettings, PersonUpgradeCredentialProvider, UpgradeAttemptOutcome,
};
use agentstudio_link_core::LinkClock;
use central_link_protocol::LinkCallRefusal;
use central_link_protocol::{
    CentralCall, CentralCallReply, CentralLinkRpc, DataFrame, FrameDirection, LinkFrame,
    TypedCallResult, decode_text, encode_text,
    person_link_rpc::{
        IssueMachineCapabilityTicketRefusal, IssueMachineCapabilityTicketResult,
        IssueMachineCapabilityTicketRpc, ListPersonSessionsRpc,
    },
};
use fleet_identity_protocol::SessionTitle;
use fleet_rpc::Envelope;
use futures_util::{SinkExt, StreamExt};
use hyper::header::SEC_WEBSOCKET_PROTOCOL;
use std::{sync::Arc, time::Duration};
use tokio_tungstenite::tungstenite::Message;

use super::super::person_link_settings::{
    CredentialFuture, PersonUpgradeCredential, SingleUseConfigBearerProvider,
};
#[derive(Default)]
pub(crate) struct FreshCredentials(u64);
impl PersonUpgradeCredentialProvider<crate::remote::person_link_settings::PersonLinkUrl>
    for FreshCredentials
{
    fn acquire<'a>(
        &'a mut self,
        url: &'a PersonLinkUrl,
        _: UpgradeAttemptOutcome,
    ) -> CredentialFuture<'a> {
        let value = if self.0 == 0 {
            BEARER.to_owned()
        } else {
            format!("{BEARER}.{}", self.0)
        };
        self.0 += 1;
        Box::pin(async move {
            Ok(PersonUpgradeCredential::new(
                url.clone(),
                PersonBearerToken::parse(&value).unwrap(),
            ))
        })
    }
}
fn replacement(
    reader: &CentralPersonLinkClient,
    value: &str,
) -> Box<dyn PersonUpgradeCredentialProvider<crate::remote::person_link_settings::PersonLinkUrl>> {
    Box::new(SingleUseConfigBearerProvider(Some(
        PersonUpgradeCredential::new(
            reader.target().clone(),
            PersonBearerToken::parse(value).unwrap(),
        ),
    )))
}

pub(crate) const ORG: &str = "01938a3e-7c2d-7a11-8b22-334455667731";
pub(crate) const MACHINE: &str = "01938a3e-7c2d-7a11-8b22-334455667741";
pub(crate) const BEARER: &str = "eyJhbGciOi.eyJzdWIi.c2ln";
pub(crate) const WAIT: Duration = Duration::from_secs(10);

/// What Central saw on one upgrade.
#[derive(Clone)]
pub(crate) struct Upgrade {
    pub path: String,
    pub subprotocol: Option<String>,
    pub authorization: bool,
    pub origin: bool,
    pub dpop: bool,
}

pub(crate) type Answer =
    Arc<dyn Fn(&CentralCall) -> TypedCallResult<CentralCallReply> + Send + Sync>;

/// How the fake ends each socket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AfterReply {
    KeepOpen,
    Close,
    DropCreateReply,
}

/// A loopback Central for the Person-Link: answers each call with `answer`.
pub(crate) struct FakePersonCentral {
    address: std::net::SocketAddr,
    accepted_bearer: Arc<StdMutex<&'static str>>,
    upgrades: Arc<StdMutex<Vec<Upgrade>>>,
    calls: Arc<StdMutex<Vec<CentralCall>>>,
    accepting: tokio::task::JoinHandle<()>,
}

impl Drop for FakePersonCentral {
    fn drop(&mut self) {
        self.accepting.abort();
    }
}

struct CheckUpgrade {
    accepted: Arc<StdMutex<&'static str>>,
    seen: Arc<StdMutex<Vec<Upgrade>>>,
    after: AfterReply,
    echo: Option<&'static str>,
}
impl tokio_tungstenite::tungstenite::handshake::server::Callback for CheckUpgrade {
    fn on_request(
        self,
        request: &Request,
        mut response: Response,
    ) -> Result<Response, ErrorResponse> {
        let Self {
            accepted,
            seen,
            after,
            echo,
        } = self;
        let header = |name| request.headers().get(name);
        let token = *accepted.lock().map_err(|_| ErrorResponse::new(None))?;
        let mut seen = seen.lock().map_err(|_| ErrorResponse::new(None))?;
        let mut expected = format!("{LINK_SUBPROTOCOL}, bearer.{token}");
        if after != AfterReply::KeepOpen && !seen.is_empty() {
            expected.push_str(&format!(".{}", seen.len()));
        }
        if header(SEC_WEBSOCKET_PROTOCOL).map(HeaderValue::as_bytes) != Some(expected.as_bytes()) {
            let mut refusal = ErrorResponse::new(None);
            *refusal.status_mut() = hyper::StatusCode::UNAUTHORIZED;
            return Err(refusal);
        }
        seen.push(Upgrade {
            path: request.uri().path().to_owned(),
            subprotocol: header(SEC_WEBSOCKET_PROTOCOL)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned),
            authorization: header(AUTHORIZATION).is_some(),
            origin: header(ORIGIN).is_some(),
            dpop: request.headers().contains_key("dpop"),
        });
        if let Some(echo) = echo {
            response
                .headers_mut()
                .insert(SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static(echo));
        }
        Ok(response)
    }
}
impl FakePersonCentral {
    pub(crate) async fn start(
        answer: Answer,
        echo: Option<&'static str>,
        after: AfterReply,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let upgrades = Arc::new(StdMutex::new(Vec::new()));
        let calls = Arc::new(StdMutex::new(Vec::new()));
        let (seen, heard) = (upgrades.clone(), calls.clone());
        let accepted_bearer = Arc::new(StdMutex::new(BEARER));
        let accepted = accepted_bearer.clone();
        let accepting = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let accepted = accepted.clone();
                let (seen, heard, answer) = (seen.clone(), heard.clone(), answer.clone());
                tokio::spawn(async move {
                    let callback = CheckUpgrade {
                        accepted,
                        seen,
                        after,
                        echo,
                    };
                    let Ok(mut socket) =
                        tokio_tungstenite::accept_hdr_async(stream, callback).await
                    else {
                        return;
                    };
                    while let Some(Ok(message)) = socket.next().await {
                        let Ok(LinkFrame::Data(DataFrame::CallCentral {
                            correlation_id,
                            request,
                        })) =
                            decode_text(message.to_text().unwrap_or(""), FrameDirection::ToCentral)
                        else {
                            continue;
                        };
                        heard.lock().unwrap().push((*request).clone());
                        if after == AfterReply::DropCreateReply
                            && matches!(&*request, CentralCall::CreateSession(_))
                        {
                            return;
                        }
                        let reply = LinkFrame::Data(DataFrame::CentralCallReply {
                            correlation_id,
                            result: Box::new(answer(&request)),
                        });
                        let text = encode_text(&reply, FrameDirection::ToRouter).unwrap();
                        if socket.send(Message::text(text)).await.is_err() {
                            return;
                        }
                        if after == AfterReply::Close {
                            let _ = socket.close(None).await;
                            return;
                        }
                    }
                });
            }
        });
        Self {
            address,
            accepted_bearer,
            upgrades,
            calls,
            accepting,
        }
    }

    pub(crate) fn settings(&self) -> PersonLinkSettings {
        PersonLinkSettings {
            url: PersonLinkUrl::parse(&format!(
                "ws://{}/v1/organizations/{ORG}/ws/cli",
                self.address
            ))
            .unwrap(),
            provider: Box::new(FreshCredentials::default()),
        }
    }

    pub(crate) fn upgrades(&self) -> Vec<Upgrade> {
        self.upgrades.lock().unwrap().clone()
    }

    pub(crate) fn calls(&self) -> Vec<CentralCall> {
        self.calls.lock().unwrap().clone()
    }
}

/// Central's answers: one session on the far Mac for a list; for a ticket, the token
/// `ticket-<n>` (n counting from 1) expiring at `expires_at_ms`, or `refusal`.
pub(crate) fn answers(
    expires_at_ms: u64,
    refusal: Option<IssueMachineCapabilityTicketRefusal>,
) -> Answer {
    let issued = Arc::new(StdMutex::new(0_u32));
    Arc::new(move |call: &CentralCall| {
        let reply = match call {
            CentralCall::ListPersonSessions(envelope) => {
                let page: PersonSessionPage = serde_json::from_value(json!({
                    "sessions": [{
                        "centralSessionId": "01938a3e-7c2d-7a11-8b22-3344556677c1",
                        "readAddress": { "machineId": MACHINE, "sessionId": "s-forty" },
                        "attachmentGeneration": 2,
                        "workspaceId": "01938a3e-7c2d-7a11-8b22-334455667755",
                        "agentProgram": "claude",
                        "title": "parser fix",
                        "sessionState": "active",
                        "registeredAt": "2026-12-10T00:00:00.000Z",
                        "settledAt": null,
                    }],
                    "next": null,
                }))
                .unwrap();
                ListPersonSessionsRpc::reply(Envelope {
                    target: envelope.target.clone(),
                    body: page,
                })
            }
            CentralCall::IssueMachineCapabilityTicket(envelope) => {
                let mut count = issued.lock().unwrap();
                *count += 1;
                let body = match &refusal {
                    Some(reason) => IssueMachineCapabilityTicketResult::Refused {
                        reason: reason.clone(),
                    },
                    None => IssueMachineCapabilityTicketResult::Issued {
                        ticket: IssuedMachineCapabilityTicket {
                            token: format!("ticket-{count}"),
                            kid: "01938a3e-7c2d-7a11-8b22-334455667761".parse().unwrap(),
                            expires_at_ms,
                            workspace_ids: vec![
                                "01938a3e-7c2d-7a11-8b22-334455667755".parse().unwrap(),
                            ],
                        },
                    },
                };
                IssueMachineCapabilityTicketRpc::reply(Envelope {
                    target: envelope.target.clone(),
                    body,
                })
            }
            _ => {
                return TypedCallResult::Refused {
                    reason: LinkCallRefusal::UnknownCall,
                };
            }
        };
        TypedCallResult::Answered { reply }
    })
}

pub(crate) async fn bounded<T>(what: &str, work: impl Future<Output = T>) -> T {
    let guard = TokioLinkClock::starting_now(UNREAD_UNIX_ORIGIN_MS);
    let limit = guard.sleep_until(guard.now().after(WAIT));
    tokio::select! {
        done = work => done,
        () = limit => panic!("no answer: {what}"),
    }
}

fn client(central: &FakePersonCentral) -> CentralPersonLinkClient {
    crate::desktop_central_transport::desktop_client(
        central.settings(),
        Arc::new(ManualLinkClock::at_unix_ms(1_796_691_000_000)),
    )
}

#[tokio::test]
async fn a_list_call_carries_the_bearer_only_in_the_subprotocol_and_reads_its_page() {
    // Arrange
    let central = FakePersonCentral::start(
        answers(0, None),
        Some(LINK_SUBPROTOCOL),
        AfterReply::KeepOpen,
    )
    .await;
    let client = client(&central);

    // Act
    let page = bounded(
        "the list",
        client.list_person_sessions(Some("parser".parse().unwrap())),
    )
    .await
    .unwrap();

    // Assert: the upgrade is the command line's, with the bearer inside the subprotocol and
    // no other credential or origin; the call names the filter; the page is Central's.
    let upgrade = &central.upgrades()[0];
    assert_eq!(upgrade.path, format!("/v1/organizations/{ORG}/ws/cli"));
    assert_eq!(
        upgrade.subprotocol.as_deref(),
        Some("switchboard.v1, bearer.eyJhbGciOi.eyJzdWIi.c2ln")
    );
    assert!(!upgrade.authorization && !upgrade.origin && !upgrade.dpop);
    let calls = central.calls();
    let [CentralCall::ListPersonSessions(call)] = calls.as_slice() else {
        panic!("not one list call: {calls:?}");
    };
    assert_eq!(call.target.as_str(), ORG);
    assert_eq!(
        call.body.title_contains.as_ref().map(SessionTitle::as_str),
        Some("parser")
    );
    assert_eq!(page.sessions.len(), 1);
    assert_eq!(page.sessions[0].read_address.session_id.as_str(), "s-forty");
}

#[tokio::test]
async fn an_issued_ticket_is_its_token_and_a_refused_one_is_typed() {
    // Arrange
    let issuing = FakePersonCentral::start(
        answers(1_796_691_300_000, None),
        Some(LINK_SUBPROTOCOL),
        AfterReply::KeepOpen,
    )
    .await;
    let refusing = FakePersonCentral::start(
        answers(
            0,
            Some(IssueMachineCapabilityTicketRefusal::NoReadableWorkspace {}),
        ),
        Some(LINK_SUBPROTOCOL),
        AfterReply::KeepOpen,
    )
    .await;
    let machine: workspace_ids::MachineId = MACHINE.parse().unwrap();

    // Act
    let issued = bounded(
        "the ticket",
        client(&issuing).issue_machine_capability_ticket(machine.clone(), None),
    )
    .await
    .unwrap();
    let refused = bounded(
        "the refusal",
        client(&refusing).issue_machine_capability_ticket(machine, None),
    )
    .await;

    // Assert
    assert_eq!(issued.ticket.as_bytes(), b"ticket-1");
    assert_eq!(issued.expires_at_ms, 1_796_691_300_000);
    assert!(!format!("{issued:?}").contains("ticket-1"));
    let calls = issuing.calls();
    let [CentralCall::IssueMachineCapabilityTicket(call)] = calls.as_slice() else {
        panic!("not one ticket call");
    };
    assert_eq!(call.body.machine_id.as_str(), MACHINE);
    assert_eq!(call.body.workspace_ids, None);
    assert_eq!(
        refused.unwrap_err(),
        PersonLinkError::TicketRefused("no-readable-workspace")
    );
}

#[tokio::test]
async fn a_101_that_does_not_name_switchboard_v1_is_refused() {
    // Arrange: one Central names no subprotocol, one echoes the bearer entry.
    let silent = FakePersonCentral::start(answers(0, None), None, AfterReply::KeepOpen).await;
    let echoing = FakePersonCentral::start(
        answers(0, None),
        Some("bearer.eyJhbGciOi.eyJzdWIi.c2ln"),
        AfterReply::KeepOpen,
    )
    .await;

    // Act
    let silent_outcome = bounded("silent", client(&silent).list_person_sessions(None)).await;
    let echoing_outcome = bounded("echoing", client(&echoing).list_person_sessions(None)).await;

    // Assert: no call was made on either.
    assert_eq!(
        silent_outcome.unwrap_err(),
        PersonLinkError::SubprotocolNotEchoed
    );
    assert_eq!(
        echoing_outcome.unwrap_err(),
        PersonLinkError::SubprotocolNotEchoed
    );
    assert!(silent.calls().is_empty() && echoing.calls().is_empty());
}

#[tokio::test]
async fn a_socket_central_closed_while_idle_costs_no_call() {
    // Arrange: Central closes each socket after one reply.
    let central = FakePersonCentral::start(
        answers(1_796_691_300_000, None),
        Some(LINK_SUBPROTOCOL),
        AfterReply::Close,
    )
    .await;
    let client = client(&central);
    let machine: workspace_ids::MachineId = MACHINE.parse().unwrap();

    // Act
    let first = bounded(
        "first",
        client.issue_machine_capability_ticket(machine.clone(), None),
    )
    .await;
    let second = bounded(
        "second",
        client.issue_machine_capability_ticket(machine, None),
    )
    .await;

    // Assert
    assert_eq!(first.unwrap().ticket.as_bytes(), b"ticket-1");
    assert_eq!(second.unwrap().ticket.as_bytes(), b"ticket-2");
    let upgrades = central.upgrades();
    assert_eq!(upgrades.len(), 2);
    assert_ne!(upgrades[0].subprotocol, upgrades[1].subprotocol);
}

#[tokio::test]
async fn update_bearer_replaces_cached_socket_and_recovers_after_old_bearer_is_revoked() {
    const ROTATED: &str = "eyJhbGciOi.eyJzdWIi.cm90YXRlZA";
    let central = FakePersonCentral::start(
        answers(1_796_691_300_000, None),
        Some(LINK_SUBPROTOCOL),
        AfterReply::KeepOpen,
    )
    .await;
    let reader = client(&central);
    bounded("initial list", reader.list_person_sessions(None))
        .await
        .unwrap();

    // Leave the established socket usable. Only a new upgrade can prove the swap.
    *central.accepted_bearer.lock().unwrap() = ROTATED;
    let refusal = bounded(
        "revoked upgrade",
        client(&central).list_person_sessions(None),
    )
    .await
    .unwrap_err();
    assert_eq!(refusal, PersonLinkError::UpgradeRefused { status: 401 });
    let diagnostic = format!("{refusal} {refusal:?}");
    assert!(!diagnostic.contains(BEARER) && !diagnostic.contains(ROTATED));
    assert!(reader.update_provider(replacement(&reader, ROTATED)).await);
    let issued = bounded(
        "new ticket",
        reader.issue_machine_capability_ticket(MACHINE.parse().unwrap(), None),
    )
    .await
    .unwrap();
    let page = bounded("new list", reader.list_person_sessions(None))
        .await
        .unwrap();

    assert!(issued.ticket.as_bytes() == b"ticket-1");
    assert_eq!(page.sessions[0].read_address.session_id.as_str(), "s-forty");
    let upgrades = central.upgrades();
    assert_eq!(upgrades.len(), 2);
    assert!(
        upgrades[1].subprotocol.as_deref()
            == Some(format!("{LINK_SUBPROTOCOL}, bearer.{ROTATED}").as_str())
    );
}

#[tokio::test]
async fn update_bearer_with_identical_token_keeps_cached_socket_open() {
    let central = FakePersonCentral::start(
        answers(0, None),
        Some(LINK_SUBPROTOCOL),
        AfterReply::KeepOpen,
    )
    .await;
    let reader = client(&central);
    bounded("initial list", reader.list_person_sessions(None))
        .await
        .unwrap();

    let changed = reader.update_provider(replacement(&reader, BEARER)).await;
    let page = bounded("same socket", reader.list_person_sessions(None))
        .await
        .unwrap();

    assert!(!changed);
    assert_eq!(page.sessions.len(), 1);
    assert_eq!(central.calls().len(), 2);
    assert_eq!(central.upgrades().len(), 1);
}
