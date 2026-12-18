//! The gateway's calls to Central for its reader over Central's Person-Link WebSocket
//! (`/v1/organizations/<org>/ws/cli`): `listPersonSessions` (`sessions/DEL-22`) and
//! `issueMachineCapabilityTicket` (`sessions/DEL-23`), each a `CallCentral` frame answered by
//! the `CentralCallReply` with its correlation id.
//!
//! One socket, opened on the first call and opened again after any failure; one call on it
//! at a time. The upgrade carries the bearer only inside `Sec-WebSocket-Protocol`
//! (`switchboard.v1, bearer.<jwt>`) and Central's 101 must name `switchboard.v1` back. Every
//! wait is on the gateway's one injected clock. Nothing here prints or carries the bearer or
//! a ticket's bytes.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use agentstudio_link_quiche::LinkClock;
use agentstudio_link_wire::WorkspaceTicketBytes;
use central_link_protocol::person_link_rpc::{
    IssueMachineCapabilityTicket, IssueMachineCapabilityTicketRefusal,
    IssueMachineCapabilityTicketResult, IssueMachineCapabilityTicketRpc, ListPersonSessions,
    ListPersonSessionsRpc, PersonSessionCursor, PersonSessionPage, PersonSessionPageLimit,
};
use central_link_protocol::{
    CentralCall, CentralCallReply, CentralLinkRpc, CorrelationId, DataFrame, FrameDirection,
    LinkCallRefusal, LinkFrame, TypedCallResult, decode_text, encode_text,
};
use fleet_identity_protocol::SessionTitle;
use fleet_rpc::Envelope;
use futures_util::{SinkExt as _, StreamExt as _};
use hyper::header::SEC_WEBSOCKET_PROTOCOL;
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use super::person_link_settings::{
    CredentialAcquisitionError, DialAttemptResult, PersonLinkSettings, PersonLinkUrl,
    PersonUpgradeCredentialProvider, ReservedUpgradeCredential, SpentBearerLedger,
    UpgradeAttemptOutcome, record_dial_outcome,
};

/// The one subprotocol Central's 101 names.
pub const LINK_SUBPROTOCOL: &str = "switchboard.v1";
/// The longest a dial and WebSocket handshake may take.
pub const CONNECT_LIMIT: Duration = Duration::from_secs(10);
/// The longest one call may wait for its reply.
pub const CALL_LIMIT: Duration = Duration::from_secs(30);

type PersonSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Why a call has no answer. None carries the bearer, a ticket or Central's text.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PersonLinkError {
    #[error("credential acquisition refused: {0}")]
    Credential(#[from] CredentialAcquisitionError),
    #[error("the Person-Link request could not be made")]
    RequestRefused,
    #[error("Central could not be reached")]
    Unreachable,
    #[error("Central refused the upgrade with HTTP {status}")]
    UpgradeRefused { status: u16 },
    #[error("Central's 101 did not name switchboard.v1")]
    SubprotocolNotEchoed,
    #[error("Central did not answer in time")]
    TimedOut,
    #[error("Central closed the link")]
    Closed,
    #[error("the link failed")]
    Transport,
    #[error("Central's reply could not be read")]
    MalformedReply,
    #[error("Central refused the call ({0})")]
    CallRefused(&'static str),
    #[error("Central refused the ticket ({0})")]
    TicketRefused(&'static str),
    #[error("Central's ticket is not one the link carries")]
    TicketMalformed,
}

impl PersonLinkError {
    /// The socket may be gone: the next call opens a new one.
    fn ends_socket(&self) -> bool {
        matches!(
            self,
            Self::TimedOut | Self::Closed | Self::Transport | Self::MalformedReply
        )
    }
}

/// A ticket Central issued for this gateway's reader.
#[derive(Clone)]
pub struct IssuedWorkspaceTicket {
    pub ticket: WorkspaceTicketBytes,
    pub expires_at_ms: u64,
}

impl fmt::Debug for IssuedWorkspaceTicket {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "IssuedWorkspaceTicket({:?}, expires_at_ms={})",
            self.ticket, self.expires_at_ms
        )
    }
}

const fn call_refusal(reason: LinkCallRefusal) -> &'static str {
    match reason {
        LinkCallRefusal::UnknownCall => "unknown-call",
        LinkCallRefusal::WrongTarget => "wrong-target",
        LinkCallRefusal::NotPermitted => "not-permitted",
        LinkCallRefusal::AuthorityLapsed { .. } => "authority-lapsed",
        LinkCallRefusal::SessionProofNotAccepted => "session-proof-not-accepted",
        LinkCallRefusal::CentralFault => "central-fault",
    }
}

const fn ticket_refusal(reason: &IssueMachineCapabilityTicketRefusal) -> &'static str {
    match reason {
        IssueMachineCapabilityTicketRefusal::NoReadableWorkspace {} => "no-readable-workspace",
        IssueMachineCapabilityTicketRefusal::WorkspaceNotReadable { .. } => {
            "workspace-not-readable"
        }
        IssueMachineCapabilityTicketRefusal::WorkspaceScopeTooWide { .. } => {
            "workspace-scope-too-wide"
        }
        IssueMachineCapabilityTicketRefusal::InvalidWorkspaceSelection {} => {
            "invalid-workspace-selection"
        }
        IssueMachineCapabilityTicketRefusal::IssuanceUnavailable {} => "issuance-unavailable",
    }
}

async fn open_socket(
    credential: ReservedUpgradeCredential,
) -> Result<PersonSocket, PersonLinkError> {
    let (url, bearer) = credential.into_parts();
    let mut request = url
        .as_str()
        .into_client_request()
        .map_err(|_| PersonLinkError::RequestRefused)?;
    let protocols = bearer
        .protocol_header()
        .map_err(|_| PersonLinkError::RequestRefused)?;
    request
        .headers_mut()
        .insert(SEC_WEBSOCKET_PROTOCOL, protocols);
    let (socket, response) = match tokio_tungstenite::connect_async_tls_with_config(
        request,
        None,
        false,
        Some(
            super::central_tls::central_tls_connector()
                .map_err(|_| PersonLinkError::RequestRefused)?,
        ),
    )
    .await
    {
        Ok(opened) => opened,
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
            return Err(PersonLinkError::UpgradeRefused {
                status: response.status().as_u16(),
            });
        }
        Err(tokio_tungstenite::tungstenite::Error::Protocol(
            tokio_tungstenite::tungstenite::error::ProtocolError::SecWebSocketSubProtocolError(_),
        )) => return Err(PersonLinkError::SubprotocolNotEchoed),
        Err(_) => return Err(PersonLinkError::Unreachable),
    };
    // Exactly one `Sec-WebSocket-Protocol` value, and it is `switchboard.v1`: a second or
    // listed value (say an echoed bearer entry) is refused.
    let mut protocols = response.headers().get_all(SEC_WEBSOCKET_PROTOCOL).iter();
    let echoed = matches!(
        (protocols.next(), protocols.next()),
        (Some(value), None) if value.as_bytes() == LINK_SUBPROTOCOL.as_bytes()
    );
    if response.status() == hyper::StatusCode::SWITCHING_PROTOCOLS && echoed {
        Ok(socket)
    } else {
        Err(PersonLinkError::SubprotocolNotEchoed)
    }
}

/// Sends one call and reads until its reply; anything else on the socket is passed over.
async fn exchange(
    socket: &mut PersonSocket,
    call: String,
    correlation_id: &CorrelationId,
) -> Result<CentralCallReply, PersonLinkError> {
    socket
        .send(Message::text(call))
        .await
        .map_err(|_| PersonLinkError::Transport)?;
    loop {
        let text = match socket.next().await {
            None | Some(Ok(Message::Close(_))) => return Err(PersonLinkError::Closed),
            Some(Err(_)) => return Err(PersonLinkError::Transport),
            Some(Ok(Message::Text(text))) => text,
            Some(Ok(_)) => continue,
        };
        let Ok(LinkFrame::Data(DataFrame::CentralCallReply {
            correlation_id: answered,
            result,
        })) = decode_text(text.as_str(), FrameDirection::ToRouter)
        else {
            continue;
        };
        if &answered != correlation_id {
            continue;
        }
        return match *result {
            TypedCallResult::Answered { reply } => Ok(reply),
            TypedCallResult::Refused { reason } => {
                Err(PersonLinkError::CallRefused(call_refusal(reason)))
            }
        };
    }
}

/// Central's Person-Link for one reader.
pub struct CentralPersonLinkClient {
    url: PersonLinkUrl,
    clock: Arc<dyn LinkClock>,
    dial: Mutex<DialOwner>,
}

pub(super) enum SendPhase {
    BeforeSend,
    Attempted,
}
struct DialOwner {
    provider: Box<dyn PersonUpgradeCredentialProvider>,
    socket: Option<PersonSocket>,
    ledger: SpentBearerLedger,
    previous: UpgradeAttemptOutcome,
    reported_503: bool,
}

impl CentralPersonLinkClient {
    pub fn new(settings: PersonLinkSettings, clock: Arc<dyn LinkClock>) -> Self {
        Self {
            url: settings.url,
            clock,
            dial: Mutex::new(DialOwner {
                provider: settings.provider,
                socket: None,
                ledger: SpentBearerLedger::default(),
                previous: UpgradeAttemptOutcome::Initial,
                reported_503: false,
            }),
        }
    }
    /// A reload cannot clear the spend history, even between sockets.
    pub async fn update_provider(
        &self,
        provider: Box<dyn PersonUpgradeCredentialProvider>,
    ) -> bool {
        let mut dial = self.dial.lock().await;
        if provider
            .configured_digest()
            .is_some_and(|digest| dial.ledger.contains(&digest))
        {
            return false;
        }
        dial.provider = provider;
        dial.socket = None;
        true
    }

    async fn dial_once(&self, dial: &mut DialOwner) -> Result<PersonSocket, PersonLinkError> {
        let previous = std::mem::replace(&mut dial.previous, UpgradeAttemptOutcome::Initial);
        let credential = dial.provider.acquire(&self.url, previous).await?;
        if !credential.matches_url(&self.url) {
            return Err(CredentialAcquisitionError::TargetMismatch.into());
        }
        let reserved = dial.ledger.reserve_for_dial(credential)?;
        // Cancellation consumes the reservation and leaves the pessimistic outcome.
        dial.previous = UpgradeAttemptOutcome::TransportOrTimeout;
        let result = open_socket(reserved).await;
        let outcome = match &result {
            Ok(_) => DialAttemptResult::Connected,
            Err(PersonLinkError::UpgradeRefused { status }) => {
                DialAttemptResult::RefusedStatus(*status)
            }
            Err(_) => DialAttemptResult::TransportError,
        };
        dial.previous = record_dial_outcome(&mut dial.reported_503, outcome);
        result
    }

    /// The first page of the sessions the reader may read, newest registration first,
    /// narrowed to titles containing `title_contains`.
    pub async fn list_person_sessions(
        &self,
        title_contains: Option<SessionTitle>,
    ) -> Result<PersonSessionPage, PersonLinkError> {
        self.list_person_sessions_after(title_contains, None).await
    }

    /// The page of the reader's sessions after `after` (the previous page's `next`), or the first.
    pub async fn list_person_sessions_after(
        &self,
        title_contains: Option<SessionTitle>,
        after: Option<PersonSessionCursor>,
    ) -> Result<PersonSessionPage, PersonLinkError> {
        let request = ListPersonSessionsRpc::request(Envelope {
            target: self.organization().clone(),
            body: ListPersonSessions {
                title_contains,
                after,
                limit: PersonSessionPageLimit::default(),
            },
        });
        let reply = self.call(request).await?;
        ListPersonSessionsRpc::take_reply(reply)
            .map(|envelope| envelope.body)
            .ok_or(PersonLinkError::MalformedReply)
    }

    /// A ticket to read sessions on `machine_id`, for `workspace_ids` or, absent, every
    /// workspace the reader may read there.
    pub async fn issue_machine_capability_ticket(
        &self,
        machine_id: workspace_ids::MachineId,
        workspace_ids: Option<Vec<workspace_ids::WorkspaceId>>,
    ) -> Result<IssuedWorkspaceTicket, PersonLinkError> {
        let request = IssueMachineCapabilityTicketRpc::request(Envelope {
            target: self.organization().clone(),
            body: IssueMachineCapabilityTicket {
                machine_id,
                workspace_ids,
            },
        });
        let reply = self.call(request).await?;
        let result = IssueMachineCapabilityTicketRpc::take_reply(reply)
            .map(|envelope| envelope.body)
            .ok_or(PersonLinkError::MalformedReply)?;
        match result {
            IssueMachineCapabilityTicketResult::Issued { ticket } => Ok(IssuedWorkspaceTicket {
                ticket: WorkspaceTicketBytes::new(ticket.token.into_bytes())
                    .map_err(|_| PersonLinkError::TicketMalformed)?,
                expires_at_ms: ticket.expires_at_ms,
            }),
            IssueMachineCapabilityTicketResult::Refused { reason } => {
                Err(PersonLinkError::TicketRefused(ticket_refusal(&reason)))
            }
        }
    }

    /// The organization every call names as its target.
    pub(crate) fn organization(&self) -> &fleet_identity_protocol::OrganizationId {
        self.url.organization()
    }

    /// One call: on the open socket, or a new one; a socket that failed before any answer is
    /// replaced once, so a socket Central closed while idle costs no call.
    pub(crate) async fn call(
        &self,
        request: CentralCall,
    ) -> Result<CentralCallReply, PersonLinkError> {
        let mut dial = self.dial.lock().await;
        let reused = dial.socket.is_some();
        match self
            .call_on(&mut dial, request.clone(), &mut SendPhase::BeforeSend)
            .await
        {
            Err(error) if reused && error.ends_socket() && error != PersonLinkError::TimedOut => {
                self.call_on(&mut dial, request, &mut SendPhase::BeforeSend)
                    .await
            }
            outcome => outcome,
        }
    }

    /// Never replay creation on a second socket after losing a reply.
    pub(super) async fn create_once(
        &self,
        request: CentralCall,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<CentralCallReply, SendPhase> {
        let mut phase = SendPhase::BeforeSend;
        let result = tokio::select! {
            biased;
            () = cancel.cancelled() => Err(PersonLinkError::Closed),
            result = async {
                let mut dial = self.dial.lock().await;
                self.call_on(&mut dial,request,&mut phase).await
            } => result,
        };
        result.map_err(|_| phase)
    }

    /// The socket is taken out of `socket` for the whole call and put back only when the call
    /// ends without breaking it: a call dropped mid-flight (a cancelled `session_list`) drops
    /// its socket with it, so no half-sent frame or unread reply waits for the next caller.
    async fn call_on(
        &self,
        dial: &mut DialOwner,
        request: CentralCall,
        phase: &mut SendPhase,
    ) -> Result<CentralCallReply, PersonLinkError> {
        let correlation_id = self.fresh_correlation_id();
        let call = encode_text(
            &LinkFrame::Data(DataFrame::CallCentral {
                correlation_id: correlation_id.clone(),
                request: Box::new(request),
            }),
            FrameDirection::ToCentral,
        )
        .map_err(|_| PersonLinkError::RequestRefused)?;
        let mut open = match dial.socket.take() {
            Some(open) => open,
            None => {
                let connect_limit = self
                    .clock
                    .sleep_until(self.clock.now().after(CONNECT_LIMIT));
                // Boxed: the TLS and WebSocket handshake state is large.
                tokio::select! {
                    opened = Box::pin(self.dial_once(dial)) => opened,
                    () = connect_limit => Err(PersonLinkError::TimedOut),
                }?
            }
        };
        *phase = SendPhase::Attempted;
        let call_limit = self.clock.sleep_until(self.clock.now().after(CALL_LIMIT));
        let outcome = tokio::select! {
            outcome = exchange(&mut open, call, &correlation_id) => outcome,
            () = call_limit => Err(PersonLinkError::TimedOut),
        };
        if !outcome.as_ref().is_err_and(PersonLinkError::ends_socket) {
            dial.socket = Some(open);
        }
        outcome
    }

    /// A fresh UUIDv7 correlation id, timed on the gateway's one clock.
    fn fresh_correlation_id(&self) -> CorrelationId {
        let millis = self.clock.now_unix_ms();
        let nanos = u32::try_from(millis % 1_000).unwrap_or_default() * 1_000_000;
        CorrelationId::mint(uuid::Timestamp::from_unix(
            uuid::NoContext,
            millis / 1_000,
            nanos,
        ))
    }
}

#[cfg(test)]
#[path = "central_person_link_test.rs"]
pub(crate) mod tests;

#[cfg(test)]
#[path = "credential_dial_test.rs"]
mod credential_tests;
