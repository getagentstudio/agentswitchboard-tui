//! Central's side of a live-link run (R2, R40; pq-cryptography R4): it signs
//! real ML-DSA-65 workspace tickets, publishes the daemon's directory record
//! and keeps the authority feed's fences. `RouterChecks` is the Router's own
//! copy of Central's keys and fences: the fake Router verifies every ticket
//! the daemon hands it with these, itself, before it reads anything, so the
//! daemon's admission alone is never trusted.
//!
//! Same construction as link-quiche's V15 harness; each test crate keeps its
//! own fixtures (AGENTS.md, test ownership).

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::Arc;

use agentstudio_link_core::{
    AuthorityFeedEpoch, AuthorityFenceState, ConnectionGrant, PeerIdentityAlgorithm,
    PeerIdentityRecord, admit_read,
};
use agentstudio_link_quiche::{LinkClock, verify_ml_dsa_65_ticket};
use agentstudio_link_wire::WorkspaceTicketBytes;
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
const RECORD_LIFETIME_MS: u64 = 3_600_000;
/// A ticket's lifetime: Central's maximum.
pub const TICKET_TTL_MS: u64 = 300_000;
/// Workspaces the fences carry floors for.
const FENCED_WORKSPACES: u16 = 8;

/// A UUIDv7's 16 bytes, all from `tag` and `index` (ascending by index).
pub fn v7_bytes(tag: u8, index: u16) -> [u8; 16] {
    let mut bytes = [tag; 16];
    bytes[..2].copy_from_slice(&index.to_be_bytes());
    bytes[6] = 0x70 | (tag & 0x0f);
    bytes[8] = 0x80 | (tag & 0x3f);
    bytes
}

/// A canonical UUIDv7 text from `tag` and `index`.
pub fn v7_text(tag: u8, index: u16) -> String {
    Uuid::from_bytes(v7_bytes(tag, index))
        .hyphenated()
        .to_string()
}

/// Workspace `index`; ids ascend with the index, as a ticket needs.
pub fn workspace(index: u16) -> WorkspaceId {
    WorkspaceId::from_bytes(v7_bytes(0x55, index)).unwrap()
}

/// Central: one organization, this machine, two member persons, a ticket
/// signing key and the authority feed.
pub struct Central {
    signing_key: PqdsaKeyPair,
    pub kid: TicketKeyId,
    pub organization: OrganizationId,
    pub machine: MachineId,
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
            persons: [
                PersonId::from_bytes(v7_bytes(0x21, 0)).unwrap(),
                PersonId::from_bytes(v7_bytes(0x21, 1)).unwrap(),
            ],
            feed_epoch: AuthorityFeedEpoch::new(Uuid::from_bytes(v7_bytes(0x71, 0))).unwrap(),
        }
    }

    /// This machine's id as the Router's read addresses spell it.
    pub fn machine_text(&self) -> String {
        Uuid::from_bytes(*self.machine.as_bytes())
            .hyphenated()
            .to_string()
    }

    /// The ticket signing key's raw ML-DSA-65 public key, as Central's key feed publishes it.
    #[cfg(feature = "staged-authority")]
    pub fn signing_public_key(&self) -> Vec<u8> {
        self.signing_key.public_key().as_ref().to_vec()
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

    /// The authority feed's fences: every floor at 1, for a daemon whose
    /// current identity is `daemon_identity_generation`.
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

    /// Central's ML-DSA-65 ticket for person 0 on `workspaces` of this
    /// machine (read and write, every captured floor at 1).
    pub fn ticket(&self, workspaces: &[WorkspaceId], issued_at_ms: u64) -> WorkspaceTicketBytes {
        self.ticket_at_epoch(workspaces, issued_at_ms, 1)
    }

    /// As `ticket`, capturing `workspace_auth_epoch` for every workspace: what Central issues
    /// after the person's membership moved to that epoch.
    pub fn ticket_at_epoch(
        &self,
        workspaces: &[WorkspaceId],
        issued_at_ms: u64,
        workspace_auth_epoch: u64,
    ) -> WorkspaceTicketBytes {
        let grants = workspaces
            .iter()
            .map(|workspace_id| WorkspaceGrant {
                workspace_id: *workspace_id,
                permissions: WorkspacePermissions::ReadWrite,
                workspace_auth_epoch,
                allowance_generation: 1,
            })
            .collect();
        let ticket_index = u16::try_from(issued_at_ms % 60_000).unwrap();
        let body = TicketBody::try_new(
            self.kid,
            TicketId::from_bytes(v7_bytes(0x7e, ticket_index)).unwrap(),
            self.organization,
            self.persons[0],
            self.machine,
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

    /// What the Router checks tickets against: its own copy.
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
    /// The grant `ticket` carries, verified by the Router itself.
    fn grant(&self, ticket: &WorkspaceTicketBytes) -> Option<ConnectionGrant> {
        let authority = AuthorityContext::for_router(
            self.organization,
            self.machine,
            &self.persons,
            &self.key_set,
        );
        let verified =
            verify_ml_dsa_65_ticket(ticket.as_bytes(), &authority, self.clock.now_unix_ms())
                .ok()?;
        let epoch = self.fence.feed_epoch?;
        Some(ConnectionGrant::capture(
            &verified,
            epoch,
            self.fence.daemon_identity_generation,
            0,
        ))
    }

    /// True when `ticket` verifies for this machine at all (a search).
    pub fn verifies(&self, ticket: &WorkspaceTicketBytes) -> bool {
        self.grant(ticket).is_some()
    }

    /// True when `ticket` admits a read of `workspace_id`.
    pub fn admits(&self, ticket: &WorkspaceTicketBytes, workspace_id: WorkspaceId) -> bool {
        self.grant(ticket).is_some_and(|grant| {
            admit_read(
                Some(&grant),
                &workspace_id,
                &self.fence,
                self.clock.now_unix_ms(),
            )
            .is_ok()
        })
    }
}
