//! The independent model the grant campaign (`connection_grant_campaign_test`)
//! checks the connection grant against (R40, R2; pq-cryptography R4).
//!
//! The model is built only from what a run drew: each ticket's claims, the
//! workspace each read asked for, and the fences the run moved. Every field
//! a grant captures, and every field a read's fence captures, is compared
//! with it here; its admission and release verdicts are the rule's, over the
//! model's values, never over the subject's.

use std::collections::BTreeMap;

use super::connection_grant_test::{
    ISSUED_AT, TicketClaims, WORKSPACES, epoch, kid, machine, organization, person, workspace,
};
use super::*;

/// The identity generation and feed epoch every grant of a run is captured
/// under.
pub(super) const SERVING_GENERATION: u64 = 1;
pub(super) const FEED_EPOCH: u8 = 0;

/// One workspace as a ticket's claims grant it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ModelWorkspace {
    pub(super) permissions: u8,
    pub(super) auth_epoch: u64,
    pub(super) allowance: u64,
}

impl ModelWorkspace {
    pub(super) fn readable(self) -> bool {
        WorkspacePermissions::from_byte(self.permissions)
            .unwrap()
            .allows_read()
    }

    fn captured(self) -> CapturedWorkspaceGrant {
        CapturedWorkspaceGrant {
            permissions: WorkspacePermissions::from_byte(self.permissions).unwrap(),
            workspace_auth_epoch: self.auth_epoch,
            allowance_generation: self.allowance,
        }
    }
}

/// Whether `granted`, for `person_id` on `workspace_id`, may still be read
/// under the fences: read permission and both workspace floors.
fn workspace_holds(
    person_id: PersonId,
    workspace_id: &WorkspaceId,
    granted: ModelWorkspace,
    fence: &AuthorityFenceState,
) -> bool {
    granted.readable()
        && fence
            .workspace_auth_epochs
            .get(&(person_id, *workspace_id))
            .is_some_and(|floor| granted.auth_epoch >= *floor)
        && fence
            .allowance_generations
            .get(workspace_id)
            .is_some_and(|floor| granted.allowance >= *floor)
}

/// What a grant installed from one ticket must hold, from its claims alone.
#[derive(Clone, Debug)]
pub(super) struct ModelGrant {
    pub(super) person: PersonId,
    pub(super) organization: OrganizationId,
    pub(super) machine: MachineId,
    pub(super) kid: TicketKeyId,
    pub(super) expires_at_ms: u64,
    pub(super) organization_revision: i64,
    pub(super) person_revision: i64,
    pub(super) feed_epoch: AuthorityFeedEpoch,
    pub(super) identity_generation: u64,
    pub(super) grant_generation: u64,
    pub(super) workspaces: BTreeMap<WorkspaceId, ModelWorkspace>,
}

impl ModelGrant {
    pub(super) fn from_claims(claims: &TicketClaims, grant_generation: u64) -> Self {
        let mut workspaces = BTreeMap::new();
        for (index, permissions, auth_epoch, allowance) in &claims.grants {
            // A workspace named twice keeps its first grant.
            workspaces
                .entry(workspace(*index))
                .or_insert(ModelWorkspace {
                    permissions: *permissions,
                    auth_epoch: *auth_epoch,
                    allowance: *allowance,
                });
        }
        Self {
            person: person(claims.person),
            organization: organization(claims.organization),
            machine: machine(claims.machine),
            kid: kid(claims.kid),
            expires_at_ms: ISSUED_AT + claims.ttl_ms,
            organization_revision: claims.organization_revision,
            person_revision: claims.person_revision,
            feed_epoch: epoch(FEED_EPOCH),
            identity_generation: SERVING_GENERATION,
            grant_generation,
            workspaces,
        }
    }

    pub(super) fn same_identity(&self, other: &Self) -> bool {
        (self.person, self.organization, self.machine)
            == (other.person, other.organization, other.machine)
    }

    /// Everything but a workspace's own floors still holds.
    fn head_holds(&self, fence: &AuthorityFenceState, now: u64) -> bool {
        fence.daemon_identity_generation == self.identity_generation
            && fence.feed_epoch == Some(self.feed_epoch)
            && now < self.expires_at_ms
            && !fence.removed_kids.contains(&self.kid)
            && fence
                .organization_revision
                .is_some_and(|floor| self.organization_revision >= floor)
            && fence
                .person_revisions
                .get(&self.person)
                .is_some_and(|floor| self.person_revision >= *floor)
    }

    /// The rule's admission verdict for a read of `target` (R40, invariant
    /// 1): outside the grant first, then the identity, then every floor.
    pub(super) fn admits(
        &self,
        target: &WorkspaceId,
        fence: &AuthorityFenceState,
        now: u64,
    ) -> Result<(), ReadAdmissionRefusal> {
        let Some(granted) = self.workspaces.get(target) else {
            return Err(ReadAdmissionRefusal::NotAdmitted);
        };
        if fence.daemon_identity_generation != self.identity_generation {
            return Err(ReadAdmissionRefusal::IdentityNotCurrent);
        }
        if self.head_holds(fence, now) && workspace_holds(self.person, target, *granted, fence) {
            Ok(())
        } else {
            Err(ReadAdmissionRefusal::NotAdmitted)
        }
    }
}

/// What one admitted read must hold: the grant as it stood at admission,
/// for the workspace the read asked for.
#[derive(Clone, Debug)]
pub(super) struct ModelRead {
    pub(super) grant: ModelGrant,
    pub(super) workspace: WorkspaceId,
    pub(super) granted: ModelWorkspace,
}

impl ModelRead {
    pub(super) fn releases(&self, fence: &AuthorityFenceState, now: u64) -> bool {
        self.grant.head_holds(fence, now)
            && workspace_holds(self.grant.person, &self.workspace, self.granted, fence)
    }

    /// Only this read's own workspace floors can have cut it.
    pub(super) fn own_floor_moved(&self, fence: &AuthorityFenceState, now: u64) -> bool {
        self.grant.head_holds(fence, now)
            && !workspace_holds(self.grant.person, &self.workspace, self.granted, fence)
    }
}

/// Every field the grant captured, against the model.
pub(super) fn assert_grant_captured(grant: &ConnectionGrant, model: &ModelGrant) {
    assert_eq!(grant.person_id(), model.person, "captured person");
    assert_eq!(grant.organization_id(), model.organization);
    assert_eq!(grant.machine_id(), model.machine);
    assert_eq!(grant.kid(), model.kid);
    assert_eq!(grant.expires_at_ms(), model.expires_at_ms);
    assert_eq!(
        grant.head.organization_revision,
        model.organization_revision
    );
    assert_eq!(grant.head.person_revision, model.person_revision);
    assert_eq!(grant.head.feed_epoch, model.feed_epoch);
    assert_eq!(
        grant.daemon_identity_generation(),
        model.identity_generation
    );
    assert_eq!(grant.grant_generation(), model.grant_generation);
    for index in 0..WORKSPACES {
        let id = workspace(index);
        assert_eq!(
            grant.workspace(&id).copied(),
            model.workspaces.get(&id).map(|granted| granted.captured()),
            "captured workspace {index}"
        );
    }
}

/// Every field the read's fence captured, against the model.
pub(super) fn assert_read_captured(read: &ReadReleaseFence, model: &ModelRead) {
    let head = &read.head;
    assert_eq!(
        read.workspace_id(),
        model.workspace,
        "the read's own workspace"
    );
    assert_eq!(
        read.workspace,
        model.granted.captured(),
        "that workspace's grant"
    );
    assert_eq!(
        (head.person_id, head.kid, head.expires_at_ms),
        (
            model.grant.person,
            model.grant.kid,
            model.grant.expires_at_ms
        )
    );
    assert_eq!(
        (head.organization_revision, head.person_revision),
        (
            model.grant.organization_revision,
            model.grant.person_revision
        )
    );
    assert_eq!(
        (head.feed_epoch, head.daemon_identity_generation),
        (model.grant.feed_epoch, model.grant.identity_generation)
    );
    assert_eq!(read.grant_generation(), model.grant.grant_generation);
}
