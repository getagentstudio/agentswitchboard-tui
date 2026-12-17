//! What one connection may read, as the daemon holds it (R40, R2;
//! pq-cryptography R4, R5): the grant a verified workspace ticket installs,
//! the fences Central's authority feed carries, and the two checks every
//! read passes, once when it is admitted and again before each byte of it is
//! released.
//!
//! Pure: the caller passes the verified ticket, the fence state and its UTC
//! clock reading. Every refusal at admission says nothing about whether the
//! session exists.

use std::collections::{BTreeMap, BTreeSet};

use agentstudio_link_wire::TicketRefusalReason;
use uuid::{Uuid, Variant};
use workspace_capability_ticket::{
    MachineId, OrganizationId, PersonId, TicketId, TicketKeyId, VerifiedWorkspaceCapabilityTicket,
    WorkspaceId, WorkspacePermissions,
};

/// One run of Central's authority feed. A new epoch means the feed started
/// over: a grant captured under another epoch releases nothing more.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AuthorityFeedEpoch(Uuid);

impl AuthorityFeedEpoch {
    /// Wraps a UUIDv7 epoch id; any other UUID is refused.
    pub fn new(id: Uuid) -> Option<Self> {
        (id.get_version_num() == 7 && id.get_variant() == Variant::RFC4122).then_some(Self(id))
    }

    pub fn id(self) -> Uuid {
        self.0
    }
}

/// The floors and removals Central's authority feed carries now. A missing
/// floor fails closed: nothing is admitted against a fence the daemon does
/// not hold.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AuthorityFenceState {
    /// `None` while the feed is unavailable.
    pub feed_epoch: Option<AuthorityFeedEpoch>,
    pub organization_revision: Option<i64>,
    pub person_revisions: BTreeMap<PersonId, i64>,
    pub workspace_auth_epochs: BTreeMap<(PersonId, WorkspaceId), u64>,
    pub allowance_generations: BTreeMap<WorkspaceId, u64>,
    pub removed_kids: BTreeSet<TicketKeyId>,
    /// The daemon's own current identity generation.
    pub daemon_identity_generation: u64,
}

/// One workspace as the ticket granted it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CapturedWorkspaceGrant {
    pub permissions: WorkspacePermissions,
    pub workspace_auth_epoch: u64,
    pub allowance_generation: u64,
}

/// The parts of a grant every check reads, shared by the connection's grant
/// and each read's release fence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GrantHead {
    person_id: PersonId,
    kid: TicketKeyId,
    expires_at_ms: u64,
    organization_revision: i64,
    person_revision: i64,
    feed_epoch: AuthorityFeedEpoch,
    daemon_identity_generation: u64,
}

/// What a verified ticket lets one connection read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionGrant {
    head: GrantHead,
    organization_id: OrganizationId,
    machine_id: MachineId,
    ticket_id: TicketId,
    workspace_grants: BTreeMap<WorkspaceId, CapturedWorkspaceGrant>,
    grant_generation: u64,
}

impl ConnectionGrant {
    /// The grant a verified ticket gives a connection served under
    /// `daemon_identity_generation`, while the authority feed runs under
    /// `feed_epoch`.
    pub fn capture(
        ticket: &VerifiedWorkspaceCapabilityTicket,
        feed_epoch: AuthorityFeedEpoch,
        daemon_identity_generation: u64,
        grant_generation: u64,
    ) -> Self {
        Self {
            head: GrantHead {
                person_id: ticket.person_id(),
                kid: ticket.kid(),
                expires_at_ms: ticket.expires_at_ms(),
                organization_revision: ticket.organization_revision(),
                person_revision: ticket.person_revision(),
                feed_epoch,
                daemon_identity_generation,
            },
            organization_id: ticket.organization_id(),
            machine_id: ticket.machine_id(),
            ticket_id: ticket.ticket_id(),
            workspace_grants: ticket
                .grants()
                .iter()
                .map(|grant| {
                    (
                        grant.workspace_id,
                        CapturedWorkspaceGrant {
                            permissions: grant.permissions,
                            workspace_auth_epoch: grant.workspace_auth_epoch,
                            allowance_generation: grant.allowance_generation,
                        },
                    )
                })
                .collect(),
            grant_generation,
        }
    }

    pub fn person_id(&self) -> PersonId {
        self.head.person_id
    }
    pub fn organization_id(&self) -> OrganizationId {
        self.organization_id
    }
    pub fn machine_id(&self) -> MachineId {
        self.machine_id
    }
    pub fn kid(&self) -> TicketKeyId {
        self.head.kid
    }
    pub fn ticket_id(&self) -> TicketId {
        self.ticket_id
    }
    pub fn expires_at_ms(&self) -> u64 {
        self.head.expires_at_ms
    }
    pub fn grant_generation(&self) -> u64 {
        self.grant_generation
    }
    pub fn daemon_identity_generation(&self) -> u64 {
        self.head.daemon_identity_generation
    }
    pub fn workspace(&self, workspace_id: &WorkspaceId) -> Option<&CapturedWorkspaceGrant> {
        self.workspace_grants.get(workspace_id)
    }
}

/// What one admitted read (a page or a follow) was admitted under: the
/// grant as it stood then, for its one workspace. A refresh later never
/// changes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadReleaseFence {
    head: GrantHead,
    workspace_id: WorkspaceId,
    workspace: CapturedWorkspaceGrant,
    grant_generation: u64,
}

impl ReadReleaseFence {
    pub fn workspace_id(&self) -> WorkspaceId {
        self.workspace_id
    }
    pub fn grant_generation(&self) -> u64 {
        self.grant_generation
    }
    pub fn expires_at_ms(&self) -> u64 {
        self.head.expires_at_ms
    }
}

/// What an admitted search was admitted under: the grant as it stood then,
/// with every workspace it lets the reader read. A search spans all of them,
/// and the hits it releases may come from any, so it releases only while
/// every one still holds. A refresh later never changes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchReleaseFence {
    head: GrantHead,
    workspaces: BTreeMap<WorkspaceId, CapturedWorkspaceGrant>,
    grant_generation: u64,
}

impl SearchReleaseFence {
    pub fn workspace_ids(&self) -> impl Iterator<Item = &WorkspaceId> {
        self.workspaces.keys()
    }
    pub fn grant_generation(&self) -> u64 {
        self.grant_generation
    }
    pub fn expires_at_ms(&self) -> u64 {
        self.head.expires_at_ms
    }
}

/// Why a read was not admitted. `NotAdmitted` covers every grant and fence
/// failure alike, so the caller learns nothing about the session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadAdmissionRefusal {
    TicketRequired,
    IdentityNotCurrent,
    NotAdmitted,
}

/// Why an admitted read may release nothing more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReleaseCutReason {
    /// The daemon's identity generation moved on.
    IdentityNotCurrent,
    /// The authority feed is unavailable or started a new epoch.
    AuthorityUnavailable,
    /// The ticket's expiry has come.
    GrantExpired,
    /// The signing key was removed or a floor moved past the grant.
    AuthorityRevoked,
}

/// Checks a grant's head and one workspace against the fences now.
fn fences_admit(
    head: &GrantHead,
    workspace: Option<(&WorkspaceId, &CapturedWorkspaceGrant)>,
    fence: &AuthorityFenceState,
    now_unix_ms: u64,
) -> Result<(), ReleaseCutReason> {
    if fence.daemon_identity_generation != head.daemon_identity_generation {
        return Err(ReleaseCutReason::IdentityNotCurrent);
    }
    if fence.feed_epoch != Some(head.feed_epoch) {
        return Err(ReleaseCutReason::AuthorityUnavailable);
    }
    if now_unix_ms >= head.expires_at_ms {
        return Err(ReleaseCutReason::GrantExpired);
    }
    let at_or_above = |captured: i64, floor: Option<&i64>| floor.is_some_and(|f| captured >= *f);
    let revoked = fence.removed_kids.contains(&head.kid)
        || !at_or_above(
            head.organization_revision,
            fence.organization_revision.as_ref(),
        )
        || !at_or_above(
            head.person_revision,
            fence.person_revisions.get(&head.person_id),
        );
    if revoked {
        return Err(ReleaseCutReason::AuthorityRevoked);
    }
    if let Some((workspace_id, grant)) = workspace {
        let epoch_floor = fence
            .workspace_auth_epochs
            .get(&(head.person_id, *workspace_id));
        let allowance_floor = fence.allowance_generations.get(workspace_id);
        let current = grant.permissions.allows_read()
            && epoch_floor.is_some_and(|floor| grant.workspace_auth_epoch >= *floor)
            && allowance_floor.is_some_and(|floor| grant.allowance_generation >= *floor);
        if !current {
            return Err(ReleaseCutReason::AuthorityRevoked);
        }
    }
    Ok(())
}

/// A ticket's grant may be installed on the connection now: the feed is
/// running, the daemon's identity is current, and the grant's key and
/// organization and person floors still stand.
pub fn check_installable(
    grant: &ConnectionGrant,
    fence: &AuthorityFenceState,
    now_unix_ms: u64,
) -> Result<(), TicketRefusalReason> {
    fences_admit(&grant.head, None, fence, now_unix_ms).map_err(|cut| match cut {
        ReleaseCutReason::IdentityNotCurrent => TicketRefusalReason::IdentityNotCurrent,
        ReleaseCutReason::AuthorityUnavailable => TicketRefusalReason::AuthorityUnavailable,
        ReleaseCutReason::GrantExpired => TicketRefusalReason::Expired,
        ReleaseCutReason::AuthorityRevoked => TicketRefusalReason::RevokedOrStaleFence,
    })
}

/// Invariant 2: a refresh installs only a grant for the same person,
/// organization and machine. Reads already admitted keep their own fences.
pub fn install_or_refresh(
    current: Option<&ConnectionGrant>,
    incoming: ConnectionGrant,
) -> Result<ConnectionGrant, TicketRefusalReason> {
    if let Some(previous) = current {
        let same = previous.head.person_id == incoming.head.person_id
            && previous.organization_id == incoming.organization_id
            && previous.machine_id == incoming.machine_id;
        if !same {
            return Err(TicketRefusalReason::RefreshIdentityMismatch);
        }
    }
    Ok(incoming)
}

/// Invariant 1: a read of `workspace_id` is admitted only under a grant
/// that holds it with read permission, on a current identity, within every
/// fence, before its expiry. The read's fence is captured here.
pub fn admit_read(
    grant: Option<&ConnectionGrant>,
    workspace_id: &WorkspaceId,
    fence: &AuthorityFenceState,
    now_unix_ms: u64,
) -> Result<ReadReleaseFence, ReadAdmissionRefusal> {
    let grant = grant.ok_or(ReadAdmissionRefusal::TicketRequired)?;
    let workspace = grant
        .workspace_grants
        .get(workspace_id)
        .ok_or(ReadAdmissionRefusal::NotAdmitted)?;
    match fences_admit(
        &grant.head,
        Some((workspace_id, workspace)),
        fence,
        now_unix_ms,
    ) {
        Ok(()) => Ok(ReadReleaseFence {
            head: grant.head,
            workspace_id: *workspace_id,
            workspace: *workspace,
            grant_generation: grant.grant_generation,
        }),
        Err(ReleaseCutReason::IdentityNotCurrent) => Err(ReadAdmissionRefusal::IdentityNotCurrent),
        Err(_) => Err(ReadAdmissionRefusal::NotAdmitted),
    }
}

/// Invariant 3: the release barrier. Nothing more of an admitted read
/// leaves once its identity, feed, expiry, key or floors no longer hold.
pub fn try_release(
    read_fence: &ReadReleaseFence,
    fence: &AuthorityFenceState,
    now_unix_ms: u64,
) -> Result<(), ReleaseCutReason> {
    fences_admit(
        &read_fence.head,
        Some((&read_fence.workspace_id, &read_fence.workspace)),
        fence,
        now_unix_ms,
    )
}

/// Invariant 1 for a search: admitted only under a grant that lets the
/// reader read at least one workspace, on a current identity, within every
/// fence of every workspace it reads, before its expiry. The search's fence
/// is captured here.
pub fn admit_search(
    grant: Option<&ConnectionGrant>,
    fence: &AuthorityFenceState,
    now_unix_ms: u64,
) -> Result<SearchReleaseFence, ReadAdmissionRefusal> {
    let grant = grant.ok_or(ReadAdmissionRefusal::TicketRequired)?;
    let search = SearchReleaseFence {
        head: grant.head,
        workspaces: grant
            .workspace_grants
            .iter()
            .filter(|(_, workspace)| workspace.permissions.allows_read())
            .map(|(workspace_id, workspace)| (*workspace_id, *workspace))
            .collect(),
        grant_generation: grant.grant_generation,
    };
    if search.workspaces.is_empty() {
        return Err(ReadAdmissionRefusal::NotAdmitted);
    }
    match try_release_search(&search, fence, now_unix_ms) {
        Ok(()) => Ok(search),
        Err(ReleaseCutReason::IdentityNotCurrent) => Err(ReadAdmissionRefusal::IdentityNotCurrent),
        Err(_) => Err(ReadAdmissionRefusal::NotAdmitted),
    }
}

/// Invariant 3 for a search: nothing more of it leaves once its identity,
/// feed, expiry or key, or the floors of any workspace it reads, no longer
/// hold.
pub fn try_release_search(
    search: &SearchReleaseFence,
    fence: &AuthorityFenceState,
    now_unix_ms: u64,
) -> Result<(), ReleaseCutReason> {
    fences_admit(&search.head, None, fence, now_unix_ms)?;
    search
        .workspaces
        .iter()
        .try_for_each(|workspace| fences_admit(&search.head, Some(workspace), fence, now_unix_ms))
}

#[cfg(test)]
#[path = "connection_grant_test.rs"]
mod connection_grant_test;

#[cfg(test)]
#[path = "connection_grant_model_test.rs"]
mod connection_grant_model_test;

#[cfg(test)]
#[path = "connection_grant_campaign_test.rs"]
mod connection_grant_campaign_test;
