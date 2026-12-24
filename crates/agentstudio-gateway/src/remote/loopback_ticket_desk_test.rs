//! Central for one Mac of `multi_machine_loopback_test`: its ticket signer, and a Person-Link in
//! memory that issues real tickets for that Mac alone and keeps when it issued each.
use super::tests::machine_id;
use crate::desktop_clock::UuidV7CorrelationIssuer;
use agentstudio_gateway_core::ports::central_transport::{
    CentralSocketError, CentralTextSocket, CentralTransportError, CentralUpgradeResponse,
    CentralWebSocketTransport, DialStageSlot,
};
use agentstudio_gateway_core::remote::{
    central_person_link::CentralPersonLinkClient,
    person_link_settings::{
        CredentialFuture, PersonBearerToken, PersonLinkSettings, PersonLinkUrl,
        PersonUpgradeCredential, PersonUpgradeCredentialProvider, UpgradeAttemptOutcome,
    },
};
use agentstudio_link_core::{AuthorityFeedEpoch, AuthorityFenceState};
use agentstudio_link_quiche::{DaemonAuthority, LinkClock, ManualLinkClock};
use aws_lc_rs::signature::{KeyPair as _, ML_DSA_65_SIGNING, PqdsaKeyPair};
use central_link_protocol::{
    CentralCall, CentralCallReply, CentralLinkRpc as _, DataFrame, FrameDirection, LinkFrame,
    TypedCallResult, decode_text, encode_text,
    person_link_rpc::{
        IssueMachineCapabilityTicketRefusal, IssueMachineCapabilityTicketResult,
        IssueMachineCapabilityTicketRpc, IssuedMachineCapabilityTicket,
    },
};
use fleet_rpc::Envelope;
use futures_util::future::BoxFuture;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use workspace_capability_ticket::{
    KeyAlgorithm, KeyPurpose, KeyState, KeyValidationStatus, ML_DSA_65_SIGNATURE_BYTES,
    MachineId as TicketMachineId, OrganizationId, PersonId, TicketBody, TicketId, TicketKeyEntry,
    TicketKeyId, ValidatedTicketKeySet, WorkspaceGrant, WorkspaceId, WorkspacePermissions,
};
use zeroize::Zeroizing;

pub(super) const START_MS: u64 = 1_796_691_000_000;

pub(super) fn fixture_id(index: u64) -> uuid::Uuid {
    agentstudio_router_broker::fresh_id(START_MS + index)
}

/// Central's signer for one Mac: only this key's tickets, naming this machine, open its daemon.
pub(super) struct TicketSigner {
    key: PqdsaKeyPair,
    key_id: TicketKeyId,
    organization: OrganizationId,
    person: PersonId,
    workspace: WorkspaceId,
    pub(super) machine: TicketMachineId,
}

impl TicketSigner {
    pub(super) fn new(machine: usize, workspace: WorkspaceId) -> Self {
        let named: uuid::Uuid = machine_id(machine).to_string().parse().unwrap();
        Self {
            key: PqdsaKeyPair::generate(&ML_DSA_65_SIGNING).unwrap(),
            key_id: TicketKeyId::from_bytes(*fixture_id(1).as_bytes()).unwrap(),
            organization: OrganizationId::from_bytes(*fixture_id(2).as_bytes()).unwrap(),
            person: PersonId::from_bytes(*fixture_id(3).as_bytes()).unwrap(),
            workspace,
            machine: TicketMachineId::from_bytes(*named.as_bytes()).unwrap(),
        }
    }

    pub(super) fn authority(&self, clock: Arc<dyn LinkClock>) -> DaemonAuthority {
        let keys = ValidatedTicketKeySet::try_new(
            1,
            [TicketKeyEntry {
                kid: self.key_id,
                algorithm: KeyAlgorithm::MlDsa65,
                purpose: KeyPurpose::WorkspaceCapabilityTicket,
                state: KeyState::Active,
                public_key: self.key.public_key().as_ref().to_vec(),
                validation: KeyValidationStatus::ValidatedByUnwrapAndDerive,
            }],
        )
        .unwrap();
        let mut fence = AuthorityFenceState {
            feed_epoch: Some(AuthorityFeedEpoch::new(fixture_id(4)).unwrap()),
            organization_revision: Some(1),
            daemon_identity_generation: 1,
            ..AuthorityFenceState::default()
        };
        fence.person_revisions.insert(self.person, 1);
        fence
            .workspace_auth_epochs
            .insert((self.person, self.workspace), 1);
        fence.allowance_generations.insert(self.workspace, 1);
        DaemonAuthority::new(clock, self.machine, self.organization, keys, fence)
    }

    /// The `serial`th ticket, good for `lifetime_ms` from `now_ms`.
    fn ticket(&self, serial: u64, now_ms: u64, lifetime_ms: u64) -> String {
        let body = TicketBody::try_new(
            self.key_id,
            TicketId::from_bytes(*fixture_id(100 + serial).as_bytes()).unwrap(),
            self.organization,
            self.person,
            self.machine,
            now_ms,
            now_ms + lifetime_ms,
            1,
            1,
            vec![WorkspaceGrant {
                workspace_id: self.workspace,
                permissions: WorkspacePermissions::ReadWrite,
                workspace_auth_epoch: 1,
                allowance_generation: 1,
            }],
        )
        .unwrap();
        let mut signature = [0_u8; ML_DSA_65_SIGNATURE_BYTES];
        self.key
            .sign(&body.signed_message(), &mut signature)
            .unwrap();
        body.encode_signed_token(&signature)
    }
}

/// Central for one Mac: every ticket it issued, by the time it was asked.
#[derive(Clone)]
pub(super) struct TicketDesk {
    pub(super) signer: Arc<TicketSigner>,
    pub(super) lifetime_ms: u64,
    pub(super) clock: ManualLinkClock,
    pub(super) issued_at_ms: Arc<Mutex<Vec<u64>>>,
    /// While set, it issues nothing.
    pub(super) closed: Arc<AtomicBool>,
}

impl TicketDesk {
    fn answer(&self, call: CentralCall) -> TypedCallResult<CentralCallReply> {
        let CentralCall::IssueMachineCapabilityTicket(asked) = call else {
            panic!("the pool asks for tickets only")
        };
        let named: uuid::Uuid = asked.body.machine_id.to_string().parse().unwrap();
        let answer = |body| TypedCallResult::Answered {
            reply: IssueMachineCapabilityTicketRpc::reply(Envelope {
                target: asked.target.clone(),
                body,
            }),
        };
        if named.as_bytes() != self.signer.machine.as_bytes() {
            return answer(IssueMachineCapabilityTicketResult::Refused {
                reason: IssueMachineCapabilityTicketRefusal::NoReadableWorkspace {},
            });
        }
        if self.closed.load(Ordering::Relaxed) {
            return answer(IssueMachineCapabilityTicketResult::Refused {
                reason: IssueMachineCapabilityTicketRefusal::IssuanceUnavailable {},
            });
        }
        let now_ms = self.clock.now_unix_ms();
        let mut issued = self.issued_at_ms.lock().unwrap();
        issued.push(now_ms);
        let serial = u64::try_from(issued.len()).unwrap();
        let ticket = IssuedMachineCapabilityTicket {
            token: self.signer.ticket(serial, now_ms, self.lifetime_ms),
            kid: fixture_id(1).to_string().parse().unwrap(),
            expires_at_ms: now_ms + self.lifetime_ms,
            workspace_ids: vec![fixture_id(6).to_string().parse().unwrap()],
        };
        answer(IssueMachineCapabilityTicketResult::Issued { ticket })
    }
}

impl TicketDesk {
    /// A new Person-Link to this desk.
    pub(super) fn person_link(&self) -> Arc<CentralPersonLinkClient> {
        let organization = fixture_id(2);
        let url = format!("wss://central.example/v1/organizations/{organization}/ws/cli");
        Arc::new(CentralPersonLinkClient::new(
            PersonLinkSettings {
                url: PersonLinkUrl::parse(&url).unwrap(),
                provider: Box::new(FreshBearers::default()),
            },
            Arc::new(self.clock.clone()),
            Arc::new(self.clone()),
            Arc::new(UuidV7CorrelationIssuer),
        ))
    }

    /// When its tickets were issued, after the start.
    pub(super) fn issued_after(&self) -> Vec<Duration> {
        let issued = self.issued_at_ms.lock().unwrap();
        let after = |at: &u64| Duration::from_millis(at - START_MS);
        issued.iter().map(after).collect()
    }
}

impl CentralWebSocketTransport for TicketDesk {
    fn connect<'a>(
        &'a self,
        _: &'a str,
        _: Zeroizing<Vec<u8>>,
        _: &'a DialStageSlot,
    ) -> BoxFuture<'a, Result<CentralUpgradeResponse, CentralTransportError>> {
        let socket = DeskSocket {
            desk: self.clone(),
            reply: None,
        };
        Box::pin(async move {
            Ok(CentralUpgradeResponse {
                status_code: 101,
                subprotocol_headers: vec![b"switchboard.v1".to_vec()],
                socket: Box::new(socket) as Box<dyn CentralTextSocket>,
            })
        })
    }
}

struct DeskSocket {
    desk: TicketDesk,
    reply: Option<String>,
}

impl CentralTextSocket for DeskSocket {
    fn send_text(&mut self, text: String) -> BoxFuture<'_, Result<(), CentralSocketError>> {
        let Ok(LinkFrame::Data(DataFrame::CallCentral {
            correlation_id,
            request,
        })) = decode_text(&text, FrameDirection::ToCentral)
        else {
            panic!("not a call to Central")
        };
        let reply = LinkFrame::Data(DataFrame::CentralCallReply {
            correlation_id,
            result: Box::new(self.desk.answer(*request)),
        });
        self.reply = Some(encode_text(&reply, FrameDirection::ToRouter).unwrap());
        Box::pin(async { Ok(()) })
    }

    fn recv_text(&mut self) -> BoxFuture<'_, Result<String, CentralSocketError>> {
        let reply = self.reply.take();
        Box::pin(async move {
            match reply {
                Some(reply) => Ok(reply),
                None => std::future::pending().await,
            }
        })
    }
}

/// A new bearer for every dial of Central, as a used one is never presented again.
#[derive(Default)]
struct FreshBearers(u64);

impl PersonUpgradeCredentialProvider<PersonLinkUrl> for FreshBearers {
    fn acquire<'a>(
        &'a mut self,
        url: &'a PersonLinkUrl,
        _: UpgradeAttemptOutcome,
    ) -> CredentialFuture<'a, PersonLinkUrl> {
        self.0 += 1;
        let bearer = PersonBearerToken::parse(&format!("bearer.{}", self.0)).unwrap();
        let credential = PersonUpgradeCredential::new(url.clone(), bearer);
        Box::pin(async move { Ok(credential) })
    }
}
