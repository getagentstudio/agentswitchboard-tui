//! The gateway's calls to Central for its reader over Central's Person-Link WebSocket
//! (`/v1/organizations/<org>/ws/cli`): `listPersonSessions` (`sessions/DEL-22`),
//! `issueMachineCapabilityTicket` (`sessions/DEL-23`) and `listOrganizationWorkspaces`.
//! Each `CallCentral` frame is answered by the `CentralCallReply` with its correlation id.
//!
//! One socket serves one call at a time. A complete but unreadable reply fails only
//! its call. The upgrade carries the bearer only inside `Sec-WebSocket-Protocol`
//! (`switchboard.v1, bearer.<jwt>`) and Central's 101 must name `switchboard.v1` back. Every
//! wait is on the gateway's one injected clock. Nothing here prints or carries the bearer or
//! a ticket's bytes.

mod person_link_workspaces;

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use super::login_pause::BrokerDialPermit;
use super::person_link_settings::{
    CredentialAcquisitionError, DialAttemptResult, PersonLinkSettings, PersonLinkUrl,
    PersonUpgradeCredentialProvider, ReservedUpgradeCredential, SpentBearerLedger,
    UpgradeAttemptOutcome, record_dial_outcome,
};
use crate::ports::central_transport::DialStageSlot;
pub use crate::ports::central_transport::{DialStage, TransportDialStage};
use crate::ports::{
    central_endpoint::CentralEndpointTarget,
    central_transport::{
        CentralSocketError, CentralTextSocket, CentralTransportError, CentralWebSocketTransport,
    },
    id_issuer::CorrelationIdIssuer,
};
use agentstudio_link_core::{LinkClock, LinkInstant};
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
use tokio::sync::Mutex;

/// The one subprotocol Central's 101 names.
pub const LINK_SUBPROTOCOL: &str = "switchboard.v1";
/// The longest a provider may take to supply a credential. Longer than the 20 s broker mint
/// deadline, so a broker-backed provider reports its own refusal first.
pub const CREDENTIAL_ACQUIRE_LIMIT: Duration = Duration::from_secs(21);
/// The longest the connection and WebSocket handshake may take once a credential is held.
pub const CONNECT_LIMIT: Duration = Duration::from_secs(10);
/// The longest one call may wait for its reply.
pub const CALL_LIMIT: Duration = Duration::from_secs(30);
pub const IDLE_SOCKET_MAX_AGE: Duration = Duration::from_secs(45);
pub const REUSED_SOCKET_CALL_LIMIT: Duration = Duration::from_secs(8);

type PersonSocket = Box<dyn CentralTextSocket>;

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
    #[error("Central dial timed out during {stage}")]
    DialTimedOut { stage: DialStage },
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

impl From<CentralSocketError> for PersonLinkError {
    fn from(error: CentralSocketError) -> Self {
        match error {
            CentralSocketError::Closed => Self::Closed,
            CentralSocketError::Transport => Self::Transport,
        }
    }
}

impl PersonLinkError {
    /// Returns `Some(marker_at_attempt)` when the failure is a broker/provider
    /// `login-required` refusal, preserving the pre-attempt wake marker sample.
    pub fn login_required_baseline(&self) -> Option<Option<uuid::Uuid>> {
        match self {
            Self::Credential(CredentialAcquisitionError::LoginRequired { marker_at_attempt }) => {
                Some(*marker_at_attempt)
            }
            _ => None,
        }
    }

    pub fn is_login_required(&self) -> bool {
        self.login_required_baseline().is_some()
    }

    pub fn is_login_pause_superseded(&self) -> bool {
        matches!(
            self,
            Self::Credential(CredentialAcquisitionError::LoginPauseSuperseded)
        )
    }

    /// The socket may be gone: the next call opens a new one.
    fn ends_socket(&self) -> bool {
        matches!(
            self,
            Self::TimedOut | Self::DialTimedOut { .. } | Self::Closed | Self::Transport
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

async fn open_socket<T: CentralEndpointTarget>(
    transport: &dyn CentralWebSocketTransport,
    credential: ReservedUpgradeCredential<T>,
    stage: &DialStageSlot,
) -> Result<PersonSocket, PersonLinkError> {
    let (url, bearer) = credential.into_parts();
    let response = transport
        .connect(url.as_str(), bearer.protocol_header_bytes(), stage)
        .await
        .map_err(|error| match error {
            CentralTransportError::RequestRefused => PersonLinkError::RequestRefused,
            CentralTransportError::HttpStatus(status) => PersonLinkError::UpgradeRefused { status },
            CentralTransportError::SubprotocolProtocolError => {
                PersonLinkError::SubprotocolNotEchoed
            }
            CentralTransportError::Unreachable => PersonLinkError::Unreachable,
        })?;
    if response.status_code != 101
        || !matches!(response.subprotocol_headers.as_slice(), [one] if one.as_slice() == LINK_SUBPROTOCOL.as_bytes())
    {
        return Err(PersonLinkError::SubprotocolNotEchoed);
    }
    Ok(response.socket)
}
// Ignore the undecodable payload, but only attribute a complete JSON frame to this call.
fn answers_call(text: &str, expected: &CorrelationId) -> bool {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct ReplyId {
        kind: String,
        correlation_id: CorrelationId,
    }
    serde_json::from_str::<ReplyId>(text)
        .is_ok_and(|reply| reply.kind == "centralCallReply" && &reply.correlation_id == expected)
}

async fn exchange(
    socket: &mut PersonSocket,
    call: String,
    correlation_id: &CorrelationId,
) -> Result<CentralCallReply, PersonLinkError> {
    socket.send_text(call).await?;
    loop {
        let text = socket.recv_text().await?;
        let result = match decode_text(&text, FrameDirection::ToRouter) {
            Ok(LinkFrame::Data(DataFrame::CentralCallReply {
                correlation_id: answered,
                result,
            })) if &answered == correlation_id => result,
            Err(_) if answers_call(&text, correlation_id) => {
                return Err(PersonLinkError::MalformedReply);
            }
            _ => continue,
        };
        return match *result {
            TypedCallResult::Answered { reply } => Ok(reply),
            TypedCallResult::Refused { reason } => {
                Err(PersonLinkError::CallRefused(call_refusal(reason)))
            }
        };
    }
}

struct WorkspaceGrant {
    expires_at_ms: u64,
    ids: Vec<workspace_ids::WorkspaceId>,
}

/// Central's Person-Link for one reader.
pub struct CentralPersonLinkClient<T: CentralEndpointTarget = PersonLinkUrl> {
    transport: Arc<dyn CentralWebSocketTransport>,
    issuer: Arc<dyn CorrelationIdIssuer>,
    url: T,
    clock: Arc<dyn LinkClock>,
    grants: std::sync::Mutex<std::collections::BTreeMap<workspace_ids::MachineId, WorkspaceGrant>>,
    workspace_names: std::sync::Mutex<std::collections::BTreeMap<String, Option<String>>>,
    dial: Mutex<DialOwner<T>>,
    recovered: tokio::sync::watch::Sender<()>,
}

pub(super) enum SendPhase {
    BeforeSend,
    Attempted,
}
struct DialOwner<T> {
    disconnected: bool,
    provider: Box<dyn PersonUpgradeCredentialProvider<T>>,
    socket: Option<(PersonSocket, LinkInstant)>,
    ledger: SpentBearerLedger,
    previous: UpgradeAttemptOutcome,
    reported_503: bool,
}

impl<T: CentralEndpointTarget> CentralPersonLinkClient<T> {
    pub fn recoveries(&self) -> tokio::sync::watch::Receiver<()> {
        self.recovered.subscribe()
    }
    pub fn target(&self) -> &T {
        &self.url
    }
    pub fn new(
        settings: PersonLinkSettings<T>,
        clock: Arc<dyn LinkClock>,
        transport: Arc<dyn CentralWebSocketTransport>,
        issuer: Arc<dyn CorrelationIdIssuer>,
    ) -> Self {
        Self {
            url: settings.url,
            transport,
            issuer,
            clock,
            grants: Default::default(),
            workspace_names: Default::default(),
            recovered: tokio::sync::watch::channel(()).0,
            dial: Mutex::new(DialOwner {
                disconnected: false,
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
        provider: Box<dyn PersonUpgradeCredentialProvider<T>>,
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

    async fn dial_once(
        &self,
        dial: &mut DialOwner<T>,
        stage: &DialStageSlot,
        permit: BrokerDialPermit,
    ) -> Result<PersonSocket, PersonLinkError> {
        // A cancelled acquisition has no outcome and must not erase the last one.
        let acquire_limit = self
            .clock
            .sleep_until(self.clock.now().after(CREDENTIAL_ACQUIRE_LIMIT));
        let acquired = tokio::select! {
            acquired = dial.provider.acquire_with_permit(&self.url, dial.previous, permit) => acquired,
            () = acquire_limit => {
                return Err(PersonLinkError::DialTimedOut { stage: DialStage::AcquireCredential });
            }
        };
        dial.previous = UpgradeAttemptOutcome::Initial;
        let credential = acquired?;
        if !credential.matches_url(&self.url) {
            return Err(CredentialAcquisitionError::TargetMismatch.into());
        }
        let reserved = dial.ledger.reserve_for_dial(credential)?;
        // Cancellation consumes the reservation and leaves the pessimistic outcome.
        dial.previous = UpgradeAttemptOutcome::TransportOrTimeout;
        let connect_limit = self
            .clock
            .sleep_until(self.clock.now().after(CONNECT_LIMIT));
        let result = tokio::select! {
            opened = open_socket(self.transport.as_ref(), reserved, stage) => opened,
            () = connect_limit => Err(PersonLinkError::DialTimedOut { stage: stage.current() }),
        };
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
        self.issue_machine_capability_ticket_with_permit(
            machine_id,
            workspace_ids,
            BrokerDialPermit::Ordinary,
        )
        .await
    }

    /// Same as [`Self::issue_machine_capability_ticket`], forwarding `permit`
    /// down to the credential provider only when a new dial actually acquires a credential.
    pub async fn issue_machine_capability_ticket_with_permit(
        &self,
        machine_id: workspace_ids::MachineId,
        workspace_ids: Option<Vec<workspace_ids::WorkspaceId>>,
        permit: BrokerDialPermit,
    ) -> Result<IssuedWorkspaceTicket, PersonLinkError> {
        let request = IssueMachineCapabilityTicketRpc::request(Envelope {
            target: self.organization().clone(),
            body: IssueMachineCapabilityTicket {
                machine_id: machine_id.clone(),
                workspace_ids: workspace_ids.clone(),
            },
        });
        let reply = self.call_with_permit(request, permit).await?;
        let result = IssueMachineCapabilityTicketRpc::take_reply(reply)
            .map(|envelope| envelope.body)
            .ok_or(PersonLinkError::MalformedReply)?;
        match result {
            IssueMachineCapabilityTicketResult::Issued { ticket } => {
                let issued = IssuedWorkspaceTicket {
                    ticket: WorkspaceTicketBytes::new(ticket.token.into_bytes())
                        .map_err(|_| PersonLinkError::TicketMalformed)?,
                    expires_at_ms: ticket.expires_at_ms,
                };
                let granted = ticket
                    .workspace_ids
                    .into_iter()
                    .filter(|id| workspace_ids.as_ref().is_none_or(|ids| ids.contains(id)))
                    .collect();
                self.grants
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(
                        machine_id,
                        WorkspaceGrant {
                            expires_at_ms: issued.expires_at_ms,
                            ids: granted,
                        },
                    );
                Ok(issued)
            }
            IssueMachineCapabilityTicketResult::Refused { reason } => {
                Err(PersonLinkError::TicketRefused(ticket_refusal(&reason)))
            }
        }
    }

    pub(super) fn active_workspaces(&self, machine: &workspace_ids::MachineId) -> Vec<String> {
        let now = self.clock.now_unix_ms();
        self.grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(machine)
            .filter(|grant| now < grant.expires_at_ms)
            .map(|grant| grant.ids.iter().map(ToString::to_string).collect())
            .unwrap_or_default()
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
        self.call_with_permit(request, BrokerDialPermit::Ordinary)
            .await
    }

    async fn call_with_permit(
        &self,
        request: CentralCall,
        permit: BrokerDialPermit,
    ) -> Result<CentralCallReply, PersonLinkError> {
        let mut dial = self.dial.lock().await;
        let cached = self.take_recent_socket(&mut dial);
        let reused = cached.is_some();
        match self
            .call_on(
                &mut dial,
                cached,
                request.clone(),
                &mut SendPhase::BeforeSend,
                permit,
            )
            .await
        {
            Err(error) if reused && error.ends_socket() => {
                self.call_on(&mut dial, None, request, &mut SendPhase::BeforeSend, permit)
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
                let cached = self.take_recent_socket(&mut dial);
                self.call_on(&mut dial, cached, request, &mut phase, BrokerDialPermit::Ordinary).await
            } => result,
        };
        result.map_err(|_| phase)
    }

    fn take_recent_socket(&self, dial: &mut DialOwner<T>) -> Option<PersonSocket> {
        let (socket, last_used) = dial.socket.take()?;
        (!self
            .clock
            .now()
            .has_reached(last_used.after(IDLE_SOCKET_MAX_AGE)))
        .then_some(socket)
    }

    /// The socket is taken out of `socket` for the whole call and put back only when the call
    /// ends without breaking it: a call dropped mid-flight (a cancelled `session_list`) drops
    /// its socket with it, so no half-sent frame or unread reply waits for the next caller.
    async fn call_on(
        &self,
        dial: &mut DialOwner<T>,
        cached: Option<PersonSocket>,
        request: CentralCall,
        phase: &mut SendPhase,
        permit: BrokerDialPermit,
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
        let (mut open, limit) = match cached {
            Some(open) => (open, REUSED_SOCKET_CALL_LIMIT),
            None => {
                let dial_stage = DialStageSlot::new_acquire();
                // Boxed: the TLS and WebSocket handshake state is large.
                let open = Box::pin(self.dial_once(dial, &dial_stage, permit))
                    .await
                    .inspect_err(|_| dial.disconnected = true)?;
                (open, CALL_LIMIT)
            }
        };
        *phase = SendPhase::Attempted;
        let call_limit = self.clock.sleep_until(self.clock.now().after(limit));
        let outcome = tokio::select! {
            outcome = exchange(&mut open, call, &correlation_id) => outcome,
            () = call_limit => Err(PersonLinkError::TimedOut),
        };
        if !outcome.as_ref().is_err_and(PersonLinkError::ends_socket) {
            dial.socket = Some((open, self.clock.now()));
            if std::mem::take(&mut dial.disconnected) {
                self.recovered.send_replace(());
            }
        } else {
            dial.disconnected = true;
        }
        outcome
    }

    /// A fresh UUIDv7 correlation id, timed on the gateway's one clock.
    fn fresh_correlation_id(&self) -> CorrelationId {
        self.issuer.next_correlation_id(self.clock.now_unix_ms())
    }
}

#[cfg(test)]
#[path = "approval_frames_test.rs"]
mod approval_frames;
#[cfg(test)]
#[path = "dial_budget_test.rs"]
mod budget_tests;

#[cfg(test)]
#[path = "central_person_link_test.rs"]
mod tests;
