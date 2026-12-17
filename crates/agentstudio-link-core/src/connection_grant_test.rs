//! The connection grant's pinned examples (R40, R2; pq-cryptography R4), and
//! the ticket fixtures its model campaign (`connection_grant_model_test`)
//! shares: ids, the claims a ticket is signed from, and a fence every base
//! claim passes.

use std::collections::BTreeSet;

use super::*;
use workspace_capability_ticket::{
    AuthorityContext, KeyAlgorithm, KeyPurpose, KeyState, KeyValidationStatus,
    ML_DSA_65_PUBLIC_KEY_BYTES, ML_DSA_65_SIGNATURE_BYTES, SignatureCheckOutcome, TicketBody,
    TicketKeyEntry, ValidatedTicketKeySet, WorkspaceGrant, prepare_ticket_verification,
};

fn v7_bytes(tag: u8) -> [u8; 16] {
    let mut bytes = [tag; 16];
    bytes[6] = 0x70 | (tag & 0x0f);
    bytes[8] = 0x80 | (tag & 0x3f);
    bytes
}

pub(super) fn person(index: u8) -> PersonId {
    PersonId::from_bytes(v7_bytes(0x20 + index)).unwrap()
}
pub(super) fn organization(index: u8) -> OrganizationId {
    OrganizationId::from_bytes(v7_bytes(0x30 + index)).unwrap()
}
pub(super) fn machine(index: u8) -> MachineId {
    MachineId::from_bytes(v7_bytes(0x40 + index)).unwrap()
}
pub(super) fn workspace(index: u8) -> WorkspaceId {
    WorkspaceId::from_bytes(v7_bytes(0x50 + index)).unwrap()
}
pub(super) fn kid(index: u8) -> TicketKeyId {
    TicketKeyId::from_bytes(v7_bytes(0x60 + index)).unwrap()
}
pub(super) fn epoch(index: u8) -> AuthorityFeedEpoch {
    AuthorityFeedEpoch::new(Uuid::from_bytes(v7_bytes(0x70 + index))).unwrap()
}

pub(super) const ISSUED_AT: u64 = 1_000_000;
pub(super) const WORKSPACES: u8 = 3;

/// What one ticket says, before it is signed and verified.
#[derive(Clone, Debug)]
pub(super) struct TicketClaims {
    pub(super) person: u8,
    pub(super) organization: u8,
    pub(super) machine: u8,
    pub(super) kid: u8,
    pub(super) ttl_ms: u64,
    pub(super) organization_revision: i64,
    pub(super) person_revision: i64,
    /// (workspace, permissions byte, auth epoch, allowance generation); a
    /// workspace named twice keeps its first grant.
    pub(super) grants: Vec<(u8, u8, u64, u64)>,
}

/// A ticket that passed decoding and authority binding, with its signature
/// verdict given as valid: the grant module trusts only verified tickets.
pub(super) fn verified(claims: &TicketClaims) -> VerifiedWorkspaceCapabilityTicket {
    let mut grants: Vec<WorkspaceGrant> = claims
        .grants
        .iter()
        .map(|(index, permissions, epoch, allowance)| WorkspaceGrant {
            workspace_id: workspace(*index),
            permissions: WorkspacePermissions::from_byte(*permissions).unwrap(),
            workspace_auth_epoch: *epoch,
            allowance_generation: *allowance,
        })
        .collect();
    // Stable: the first grant naming a workspace is the one kept.
    grants.sort_by_key(|grant| grant.workspace_id);
    grants.dedup_by_key(|grant| grant.workspace_id);
    let body = TicketBody::try_new(
        kid(claims.kid),
        TicketId::from_bytes(v7_bytes(0x7f)).unwrap(),
        organization(claims.organization),
        person(claims.person),
        machine(claims.machine),
        ISSUED_AT,
        ISSUED_AT + claims.ttl_ms,
        claims.organization_revision,
        claims.person_revision,
        grants,
    )
    .unwrap();
    let token = body.encode_signed_token(&[0; ML_DSA_65_SIGNATURE_BYTES]);
    let key_set = ValidatedTicketKeySet::try_new(
        1,
        [TicketKeyEntry {
            kid: kid(claims.kid),
            algorithm: KeyAlgorithm::MlDsa65,
            purpose: KeyPurpose::WorkspaceCapabilityTicket,
            state: KeyState::Active,
            public_key: vec![0; ML_DSA_65_PUBLIC_KEY_BYTES],
            validation: KeyValidationStatus::ValidatedByUnwrapAndDerive,
        }],
    )
    .unwrap();
    let persons: BTreeSet<PersonId> = [person(claims.person)].into();
    let authority = AuthorityContext::for_router(
        organization(claims.organization),
        machine(claims.machine),
        &persons,
        &key_set,
    );
    prepare_ticket_verification(token.as_bytes(), &authority, ISSUED_AT)
        .unwrap()
        .finish(SignatureCheckOutcome::Valid)
        .unwrap()
}

pub(super) fn base_claims() -> TicketClaims {
    TicketClaims {
        person: 0,
        organization: 0,
        machine: 0,
        kid: 0,
        ttl_ms: 300_000,
        organization_revision: 5,
        person_revision: 5,
        grants: vec![(0, 0x01, 5, 5), (1, 0x03, 5, 5), (2, 0x02, 5, 5)],
    }
}

/// Fences every base-claims grant passes: floors at 5 for both persons and
/// every workspace, feed epoch 0, identity generation 1.
pub(super) fn base_fence() -> AuthorityFenceState {
    let mut fence = AuthorityFenceState {
        feed_epoch: Some(epoch(0)),
        organization_revision: Some(5),
        daemon_identity_generation: 1,
        ..AuthorityFenceState::default()
    };
    for person_index in 0..2 {
        fence.person_revisions.insert(person(person_index), 5);
        for index in 0..WORKSPACES {
            fence
                .workspace_auth_epochs
                .insert((person(person_index), workspace(index)), 5);
        }
    }
    for index in 0..WORKSPACES {
        fence.allowance_generations.insert(workspace(index), 5);
    }
    fence
}

#[test]
fn a_read_without_any_grant_is_refused_as_ticket_required() {
    let refused = admit_read(None, &workspace(0), &base_fence(), ISSUED_AT);

    assert_eq!(refused, Err(ReadAdmissionRefusal::TicketRequired));
}

#[test]
fn a_grant_is_not_installable_while_the_feed_is_unavailable_or_the_identity_moved() {
    let grant = ConnectionGrant::capture(&verified(&base_claims()), epoch(0), 1, 1);
    let mut unavailable = base_fence();
    unavailable.feed_epoch = None;
    let mut replaced = base_fence();
    replaced.daemon_identity_generation = 2;
    let mut removed = base_fence();
    removed.removed_kids.insert(kid(0));

    assert_eq!(check_installable(&grant, &base_fence(), ISSUED_AT), Ok(()));
    assert_eq!(
        check_installable(&grant, &unavailable, ISSUED_AT),
        Err(TicketRefusalReason::AuthorityUnavailable)
    );
    assert_eq!(
        check_installable(&grant, &replaced, ISSUED_AT),
        Err(TicketRefusalReason::IdentityNotCurrent)
    );
    assert_eq!(
        check_installable(&grant, &removed, ISSUED_AT),
        Err(TicketRefusalReason::RevokedOrStaleFence)
    );
    assert_eq!(
        check_installable(&grant, &base_fence(), grant.expires_at_ms()),
        Err(TicketRefusalReason::Expired)
    );
}

#[test]
fn a_refresh_naming_another_person_organization_or_machine_is_refused_alone() {
    let current = ConnectionGrant::capture(&verified(&base_claims()), epoch(0), 1, 1);
    let changed = |change: fn(&mut TicketClaims)| {
        let mut claims = base_claims();
        change(&mut claims);
        ConnectionGrant::capture(&verified(&claims), epoch(0), 1, 2)
    };
    let same = changed(|claims| claims.ttl_ms = 200_000);

    for incoming in [
        changed(|claims| claims.person = 1),
        changed(|claims| claims.organization = 1),
        changed(|claims| claims.machine = 1),
    ] {
        assert_eq!(
            install_or_refresh(Some(&current), incoming),
            Err(TicketRefusalReason::RefreshIdentityMismatch)
        );
    }
    assert_eq!(install_or_refresh(Some(&current), same.clone()), Ok(same));
}

#[test]
fn a_read_held_under_grant_a_is_cut_at_as_expiry_while_grant_b_admits_new_reads() {
    let mut short = base_claims();
    short.ttl_ms = 100_000;
    let grant_a = ConnectionGrant::capture(&verified(&short), epoch(0), 1, 1);
    let held = admit_read(Some(&grant_a), &workspace(0), &base_fence(), ISSUED_AT).unwrap();
    let grant_b = install_or_refresh(
        Some(&grant_a),
        ConnectionGrant::capture(&verified(&base_claims()), epoch(0), 1, 2),
    )
    .unwrap();
    let a_expired = ISSUED_AT + 100_000;

    let released_before = try_release(&held, &base_fence(), a_expired - 1);
    let released_at = try_release(&held, &base_fence(), a_expired);
    let new_read = admit_read(Some(&grant_b), &workspace(0), &base_fence(), a_expired);

    assert_eq!(released_before, Ok(()));
    assert_eq!(released_at, Err(ReleaseCutReason::GrantExpired));
    assert_eq!(held.grant_generation(), 1);
    assert_eq!(new_read.map(|read| read.grant_generation()), Ok(2));
}

#[test]
fn a_search_holds_every_readable_workspace_and_is_cut_when_any_of_their_floors_moves() {
    // Arrange: workspaces 0 and 1 are granted for reading, 2 is not.
    let grant = ConnectionGrant::capture(&verified(&base_claims()), epoch(0), 1, 1);
    let search = admit_search(Some(&grant), &base_fence(), ISSUED_AT).unwrap();
    let floor_moved = |index: u8| {
        let mut fence = base_fence();
        fence
            .workspace_auth_epochs
            .insert((person(0), workspace(index)), 6);
        fence
    };

    // Act
    let held: Vec<WorkspaceId> = search.workspace_ids().copied().collect();
    let released = try_release_search(&search, &base_fence(), ISSUED_AT);
    let cut_by: Vec<Result<(), ReleaseCutReason>> = (0..WORKSPACES)
        .map(|index| try_release_search(&search, &floor_moved(index), ISSUED_AT))
        .collect();
    let at_expiry = try_release_search(&search, &base_fence(), search.expires_at_ms());

    // Assert
    assert_eq!(held, vec![workspace(0), workspace(1)]);
    assert_eq!(released, Ok(()));
    assert_eq!(
        cut_by,
        vec![
            Err(ReleaseCutReason::AuthorityRevoked),
            Err(ReleaseCutReason::AuthorityRevoked),
            Ok(()),
        ],
        "a floor of a workspace the search does not read changes nothing"
    );
    assert_eq!(at_expiry, Err(ReleaseCutReason::GrantExpired));
    assert_eq!(search.grant_generation(), 1);
}

#[test]
fn a_search_is_refused_without_a_grant_a_readable_workspace_or_a_current_fence() {
    let mut unreadable = base_claims();
    unreadable.grants = vec![(2, 0x02, 5, 5)];
    let grant = ConnectionGrant::capture(&verified(&base_claims()), epoch(0), 1, 1);
    let without_read = ConnectionGrant::capture(&verified(&unreadable), epoch(0), 1, 1);
    let mut revoked = base_fence();
    revoked
        .workspace_auth_epochs
        .insert((person(0), workspace(1)), 6);
    let mut replaced = base_fence();
    replaced.daemon_identity_generation = 2;

    assert_eq!(
        admit_search(None, &base_fence(), ISSUED_AT),
        Err(ReadAdmissionRefusal::TicketRequired)
    );
    assert_eq!(
        admit_search(Some(&without_read), &base_fence(), ISSUED_AT),
        Err(ReadAdmissionRefusal::NotAdmitted)
    );
    assert_eq!(
        admit_search(Some(&grant), &revoked, ISSUED_AT),
        Err(ReadAdmissionRefusal::NotAdmitted)
    );
    assert_eq!(
        admit_search(Some(&grant), &replaced, ISSUED_AT),
        Err(ReadAdmissionRefusal::IdentityNotCurrent)
    );
}

#[test]
fn a_feed_restart_cuts_reads_admitted_under_the_old_epoch() {
    let grant = ConnectionGrant::capture(&verified(&base_claims()), epoch(0), 1, 1);
    let read = admit_read(Some(&grant), &workspace(0), &base_fence(), ISSUED_AT).unwrap();
    let mut restarted = base_fence();
    restarted.feed_epoch = Some(epoch(1));

    assert_eq!(
        try_release(&read, &restarted, ISSUED_AT),
        Err(ReleaseCutReason::AuthorityUnavailable)
    );
}
