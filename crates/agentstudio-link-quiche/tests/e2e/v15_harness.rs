//! V15's stand-ins for Central and the Router (R40, R2; pq-cryptography
//! R4, R5, V3).
//!
//! `Central` signs real ML-DSA-65 workspace tickets, publishes directory
//! records and keeps the authority feed's fences. `V15Router` is the
//! scripted Router: it maps sessions to workspaces, and verifies the ticket
//! the daemon hands it with each admitted read itself, against its own key
//! set and fences, before it reads anything (R2: the daemon's admission
//! alone is never trusted). It counts every read the daemon attempted, every
//! verification it ran and every read it admitted. It stands in for the
//! real Router's contract only (mac-cutover/DEL-15).

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::sync::Arc;

use agentstudio_link_core::{
    AuthorityFeedEpoch, AuthorityFenceState, ConnectionGrant, PeerIdentityAlgorithm,
    PeerIdentityRecord, admit_read,
};
use agentstudio_link_quiche::{
    CommandAnswer, CommandKey, LinkClock, ScriptedSource, SourceEvent, SourcePage,
    verify_ml_dsa_65_ticket,
};
use agentstudio_link_wire::{
    CommandCall, CommandWireOutcome, EventNumber, PageEnd, PageRefusalReason, PageRequest,
    RequestId, RouterFrame, RouterReply, SessionRef, WorkspaceTicketBytes,
};
use aws_lc_rs::signature::{KeyPair as _, ML_DSA_65_SIGNING, PqdsaKeyPair};
use uuid::Uuid;
use workspace_capability_ticket::{
    AuthorityContext, KeyAlgorithm, KeyPurpose, KeyState, KeyValidationStatus,
    ML_DSA_65_SIGNATURE_BYTES, MachineId, OrganizationId, PersonId, TicketBody, TicketId,
    TicketKeyEntry, TicketKeyId, ValidatedTicketKeySet, WorkspaceGrant, WorkspaceId,
    WorkspacePermissions,
};

/// Where the run's UTC clock starts.
pub const UTC_START_MS: u64 = 1_796_691_000_000;
/// How long a directory record stays valid from the start.
pub const RECORD_LIFETIME_MS: u64 = 3_600_000;
/// A ticket's lifetime: Central's maximum.
pub const TICKET_TTL_MS: u64 = 300_000;
/// Workspaces the fences carry floors for.
const FENCED_WORKSPACES: u16 = 200;

/// A UUIDv7's 16 bytes, all from `tag` and `index` (ascending by index).
pub fn v7_bytes(tag: u8, index: u16) -> [u8; 16] {
    let mut bytes = [tag; 16];
    bytes[..2].copy_from_slice(&index.to_be_bytes());
    bytes[6] = 0x70 | (tag & 0x0f);
    bytes[8] = 0x80 | (tag & 0x3f);
    bytes
}

/// Workspace `index`; ids ascend with the index, as a ticket needs.
pub fn workspace(index: u16) -> WorkspaceId {
    WorkspaceId::from_bytes(v7_bytes(0x55, index)).unwrap()
}

pub fn live_frame(seed: u64, len: usize) -> RouterFrame {
    RouterFrame::new(
        (0..len)
            .map(|index| u8::try_from((seed + index as u64) % 251).unwrap())
            .collect(),
    )
    .unwrap()
}

/// Central's side of the run: one organization, the machine and another,
/// two member persons, a ticket signing key and the authority feed.
pub struct Central {
    signing_key: PqdsaKeyPair,
    pub kid: TicketKeyId,
    pub organization: OrganizationId,
    pub machine: MachineId,
    pub other_machine: MachineId,
    pub persons: [PersonId; 2],
    pub feed_epoch: AuthorityFeedEpoch,
}

impl Central {
    pub fn new() -> Self {
        Self {
            signing_key: PqdsaKeyPair::generate(&ML_DSA_65_SIGNING).unwrap(),
            kid: TicketKeyId::from_bytes(v7_bytes(0x61, 0)).unwrap(),
            organization: OrganizationId::from_bytes(v7_bytes(0x31, 0)).unwrap(),
            machine: MachineId::from_bytes(v7_bytes(0x41, 0)).unwrap(),
            other_machine: MachineId::from_bytes(v7_bytes(0x41, 1)).unwrap(),
            persons: [
                PersonId::from_bytes(v7_bytes(0x21, 0)).unwrap(),
                PersonId::from_bytes(v7_bytes(0x21, 1)).unwrap(),
            ],
            feed_epoch: AuthorityFeedEpoch::new(Uuid::from_bytes(v7_bytes(0x71, 0))).unwrap(),
        }
    }

    pub fn key_set(&self) -> ValidatedTicketKeySet {
        ValidatedTicketKeySet::try_new(
            1,
            [TicketKeyEntry {
                kid: self.kid,
                algorithm: KeyAlgorithm::MlDsa65,
                purpose: KeyPurpose::WorkspaceCapabilityTicket,
                state: KeyState::Active,
                public_key: self.signing_key.public_key().as_ref().to_vec(),
                validation: KeyValidationStatus::ValidatedByUnwrapAndDerive,
            }],
        )
        .unwrap()
    }

    /// The authority feed's fences: every floor at 1 for both persons and
    /// the first 200 workspaces, for a daemon whose current identity is
    /// `daemon_identity_generation`.
    pub fn fence(&self, daemon_identity_generation: u64) -> AuthorityFenceState {
        let mut fence = AuthorityFenceState {
            feed_epoch: Some(self.feed_epoch),
            organization_revision: Some(1),
            daemon_identity_generation,
            ..AuthorityFenceState::default()
        };
        for person in self.persons {
            fence.person_revisions.insert(person, 1);
            for index in 0..FENCED_WORKSPACES {
                fence
                    .workspace_auth_epochs
                    .insert((person, workspace(index)), 1);
            }
        }
        for index in 0..FENCED_WORKSPACES {
            fence.allowance_generations.insert(workspace(index), 1);
        }
        fence
    }

    /// Central's ML-DSA-65 ticket for `person` on `workspaces` of this
    /// machine (read and write, every captured floor at 1).
    pub fn ticket(
        &self,
        person: usize,
        workspaces: &[WorkspaceId],
        issued_at_ms: u64,
    ) -> WorkspaceTicketBytes {
        self.ticket_on(self.machine, person, workspaces, issued_at_ms)
    }

    /// As `ticket`, naming `machine`.
    pub fn ticket_on(
        &self,
        machine: MachineId,
        person: usize,
        workspaces: &[WorkspaceId],
        issued_at_ms: u64,
    ) -> WorkspaceTicketBytes {
        let grants = workspaces
            .iter()
            .map(|workspace_id| WorkspaceGrant {
                workspace_id: *workspace_id,
                permissions: WorkspacePermissions::ReadWrite,
                workspace_auth_epoch: 1,
                allowance_generation: 1,
            })
            .collect();
        let ticket_index = u16::try_from(issued_at_ms % 60_000).unwrap();
        let body = TicketBody::try_new(
            self.kid,
            TicketId::from_bytes(v7_bytes(0x7e, ticket_index)).unwrap(),
            self.organization,
            self.persons[person],
            machine,
            issued_at_ms,
            issued_at_ms + TICKET_TTL_MS,
            1,
            1,
            grants,
        )
        .unwrap();
        let mut signature = [0_u8; ML_DSA_65_SIGNATURE_BYTES];
        let written = self
            .signing_key
            .sign(&body.signed_message(), &mut signature)
            .unwrap();
        assert_eq!(written, ML_DSA_65_SIGNATURE_BYTES);
        WorkspaceTicketBytes::new(body.encode_signed_token(&signature).into_bytes()).unwrap()
    }

    /// The directory record of a daemon key at `address`.
    pub fn record(
        &self,
        public_key: &[u8],
        generation: u64,
        address: SocketAddr,
    ) -> PeerIdentityRecord {
        PeerIdentityRecord {
            algorithm: PeerIdentityAlgorithm::MlDsa65,
            public_key: public_key.to_vec(),
            identity_key_id: Uuid::from_bytes(v7_bytes(0x51, u16::try_from(generation).unwrap())),
            generation,
            machine_id: Uuid::from_bytes(*self.machine.as_bytes()),
            organization_id: Uuid::from_bytes(*self.organization.as_bytes()),
            address,
            not_after_unix_ms: UTC_START_MS + RECORD_LIFETIME_MS,
        }
    }

    /// What the Router checks tickets against, its own copy.
    pub fn router_checks(&self, clock: Arc<dyn LinkClock>) -> RouterChecks {
        RouterChecks {
            key_set: self.key_set(),
            organization: self.organization,
            machine: self.machine,
            persons: self.persons.into_iter().collect(),
            fence: self.fence(1),
            clock,
        }
    }
}

/// The Router's own authority: Central's keys and fences as it holds them.
pub struct RouterChecks {
    key_set: ValidatedTicketKeySet,
    organization: OrganizationId,
    machine: MachineId,
    persons: BTreeSet<PersonId>,
    pub fence: AuthorityFenceState,
    clock: Arc<dyn LinkClock>,
}

impl RouterChecks {
    /// Verifies `ticket` itself and admits a read of `workspace_id` under it.
    fn admits(&self, ticket: Option<&WorkspaceTicketBytes>, workspace_id: WorkspaceId) -> bool {
        let Some(ticket) = ticket else {
            return false;
        };
        let now = self.clock.now_unix_ms();
        let authority = AuthorityContext::for_router(
            self.organization,
            self.machine,
            &self.persons,
            &self.key_set,
        );
        let Ok(verified) = verify_ml_dsa_65_ticket(ticket.as_bytes(), &authority, now) else {
            return false;
        };
        let Some(epoch) = self.fence.feed_epoch else {
            return false;
        };
        let grant =
            ConnectionGrant::capture(&verified, epoch, self.fence.daemon_identity_generation, 0);
        admit_read(Some(&grant), &workspace_id, &self.fence, now).is_ok()
    }
}

/// The scripted Router.
pub struct V15Router {
    pub session_workspaces: BTreeMap<String, WorkspaceId>,
    /// Sessions that exist only on this Mac: in no workspace.
    pub local_sessions: BTreeSet<String>,
    /// Sessions whose page is one item of this many bytes.
    pub large_pages: BTreeMap<String, usize>,
    /// Sessions whose admitted page the case writes itself, with
    /// `DaemonCommand::RawPageBytes`.
    pub raw_pages: BTreeSet<String>,
    pub checks: Option<RouterChecks>,
    /// Reads the daemon asked for, admitted or not.
    pub attempted_reads: u64,
    /// Ticket verifications the Router ran itself.
    pub ticket_verifications: u64,
    /// Reads the Router admitted and served.
    pub admitted_reads: u64,
    pub page_reads: Vec<RequestId>,
    pub follow_reads: u64,
    /// The sessions of the command calls the daemon admitted and asked for, in order.
    pub command_calls: Vec<String>,
}

impl V15Router {
    pub fn new() -> Self {
        Self {
            session_workspaces: BTreeMap::new(),
            local_sessions: BTreeSet::new(),
            large_pages: BTreeMap::new(),
            raw_pages: BTreeSet::new(),
            checks: None,
            attempted_reads: 0,
            ticket_verifications: 0,
            admitted_reads: 0,
            page_reads: Vec::new(),
            follow_reads: 0,
            command_calls: Vec::new(),
        }
    }

    pub fn with_session(mut self, name: &str, workspace_id: WorkspaceId) -> Self {
        self.session_workspaces
            .insert(name.to_owned(), workspace_id);
        self
    }

    pub fn with_local_session(mut self, name: &str) -> Self {
        self.local_sessions.insert(name.to_owned());
        self
    }

    pub fn with_large_page(mut self, name: &str, workspace_id: WorkspaceId, len: usize) -> Self {
        self.large_pages.insert(name.to_owned(), len);
        self.with_session(name, workspace_id)
    }

    pub fn with_raw_page(mut self, name: &str, workspace_id: WorkspaceId) -> Self {
        self.raw_pages.insert(name.to_owned());
        self.with_session(name, workspace_id)
    }

    /// Counts the attempt, verifies the ticket itself, and says whether the
    /// read is admitted.
    fn admit(&mut self, session: &SessionRef, ticket: Option<&WorkspaceTicketBytes>) -> bool {
        self.attempted_reads += 1;
        let Some(workspace_id) = self.session_workspaces.get(&session.session_id).copied() else {
            return false;
        };
        let Some(checks) = &self.checks else {
            return false;
        };
        if ticket.is_some() {
            self.ticket_verifications += 1;
        }
        let admitted = checks.admits(ticket, workspace_id);
        if admitted {
            self.admitted_reads += 1;
        }
        admitted
    }
}

impl ScriptedSource for V15Router {
    fn read_page(&mut self, request: &PageRequest) -> SourcePage {
        self.read_page_admitted(request, None)
    }

    fn read_page_admitted(
        &mut self,
        request: &PageRequest,
        ticket: Option<&WorkspaceTicketBytes>,
    ) -> SourcePage {
        if !self.admit(&request.session, ticket) {
            return SourcePage::ending(PageEnd::Refused {
                reason: PageRefusalReason::NotAdmitted,
            });
        }
        self.page_reads.push(request.request_id);
        if self.raw_pages.contains(&request.session.session_id) {
            return SourcePage {
                items: Vec::new(),
                end: PageEnd::Whole {
                    as_of: 7,
                    item_count: 1,
                },
                raw_bytes_follow: true,
            };
        }
        let len = self
            .large_pages
            .get(&request.session.session_id)
            .copied()
            .unwrap_or(8);
        SourcePage::whole(vec![live_frame(request.request_id.0, len)], 7)
    }

    fn cancel_read(&mut self, _request: RequestId) {}

    fn follow_from(&mut self, session: &SessionRef, after: EventNumber) -> Vec<SourceEvent> {
        self.follow_from_admitted(session, after, None)
    }

    fn follow_from_admitted(
        &mut self,
        session: &SessionRef,
        _after: EventNumber,
        ticket: Option<&WorkspaceTicketBytes>,
    ) -> Vec<SourceEvent> {
        if self.admit(session, ticket) {
            self.follow_reads += 1;
        }
        Vec::new()
    }

    fn session_workspace(&self, session: &SessionRef) -> Option<WorkspaceId> {
        self.session_workspaces.get(&session.session_id).copied()
    }

    /// Records the call the daemon admitted and answers it at once.
    fn call_command_on(
        &mut self,
        _command: CommandKey,
        call: &CommandCall,
        _ticket: Option<&WorkspaceTicketBytes>,
    ) -> CommandAnswer {
        self.command_calls.push(call.session.session_id.clone());
        let reply = RouterReply::new(b"{\"kind\":\"answered\"}".to_vec()).unwrap();
        CommandAnswer::Now(CommandWireOutcome::Answered(reply))
    }
}
