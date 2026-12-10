//! The connection grant against the rule (R40, R2; pq-cryptography R4):
//! random runs of admissions, refreshes, fence advances, key removals, feed
//! restarts, identity replacements and clock moves. Admission follows the
//! rule exactly; a refresh for another identity is refused and changes
//! nothing; a read's fence keeps what it was admitted under; and once a
//! read's release is cut it never releases again.

use std::collections::BTreeSet;

use hegel::TestCase;
use hegel::generators as gs;

use super::*;
use agentstudio_test_support::{ReachTracker, campaign_settings};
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

fn person(index: u8) -> PersonId {
    PersonId::from_bytes(v7_bytes(0x20 + index)).unwrap()
}
fn organization(index: u8) -> OrganizationId {
    OrganizationId::from_bytes(v7_bytes(0x30 + index)).unwrap()
}
fn machine(index: u8) -> MachineId {
    MachineId::from_bytes(v7_bytes(0x40 + index)).unwrap()
}
fn workspace(index: u8) -> WorkspaceId {
    WorkspaceId::from_bytes(v7_bytes(0x50 + index)).unwrap()
}
fn kid(index: u8) -> TicketKeyId {
    TicketKeyId::from_bytes(v7_bytes(0x60 + index)).unwrap()
}
fn epoch(index: u8) -> AuthorityFeedEpoch {
    AuthorityFeedEpoch::new(Uuid::from_bytes(v7_bytes(0x70 + index))).unwrap()
}

const ISSUED_AT: u64 = 1_000_000;
const WORKSPACES: u8 = 3;

/// What one ticket says, before it is signed and verified.
#[derive(Clone, Debug)]
struct TicketClaims {
    person: u8,
    organization: u8,
    machine: u8,
    kid: u8,
    ttl_ms: u64,
    organization_revision: i64,
    person_revision: i64,
    /// (workspace, permissions byte, auth epoch, allowance generation)
    grants: Vec<(u8, u8, u64, u64)>,
}

/// A ticket that passed decoding and authority binding, with its signature
/// verdict given as valid: the grant module trusts only verified tickets.
fn verified(claims: &TicketClaims) -> VerifiedWorkspaceCapabilityTicket {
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

fn base_claims() -> TicketClaims {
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
fn base_fence() -> AuthorityFenceState {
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

/// The rule's admission verdict, written from R40 and the plan's
/// invariant 1, independent of the module's own checks.
fn rule_admits(
    grant: &ConnectionGrant,
    target: &WorkspaceId,
    fence: &AuthorityFenceState,
    now: u64,
) -> Result<(), ReadAdmissionRefusal> {
    let Some(captured) = grant.workspace(target) else {
        return Err(ReadAdmissionRefusal::NotAdmitted);
    };
    if fence.daemon_identity_generation != grant.daemon_identity_generation() {
        return Err(ReadAdmissionRefusal::IdentityNotCurrent);
    }
    let person_id = grant.person_id();
    let floors_hold = fence.feed_epoch.is_some()
        && fence.feed_epoch == Some(epoch_of(grant))
        && now < grant.expires_at_ms()
        && !fence.removed_kids.contains(&grant.kid())
        && fence
            .organization_revision
            .is_some_and(|floor| grant_revisions(grant).0 >= floor)
        && fence
            .person_revisions
            .get(&person_id)
            .is_some_and(|floor| grant_revisions(grant).1 >= *floor)
        && captured.permissions.allows_read()
        && fence
            .workspace_auth_epochs
            .get(&(person_id, *target))
            .is_some_and(|floor| captured.workspace_auth_epoch >= *floor)
        && fence
            .allowance_generations
            .get(target)
            .is_some_and(|floor| captured.allowance_generation >= *floor);
    if floors_hold {
        Ok(())
    } else {
        Err(ReadAdmissionRefusal::NotAdmitted)
    }
}

/// The rule's release verdict for a read, from what it was admitted under:
/// the same identity generation and feed epoch, before expiry, its key not
/// removed, and every floor still at or below what it captured.
fn rule_releases(read: &ReadReleaseFence, fence: &AuthorityFenceState, now: u64) -> bool {
    let head = &read.head;
    fence.daemon_identity_generation == head.daemon_identity_generation
        && fence.feed_epoch == Some(head.feed_epoch)
        && now < head.expires_at_ms
        && !fence.removed_kids.contains(&head.kid)
        && fence
            .organization_revision
            .is_some_and(|floor| head.organization_revision >= floor)
        && fence
            .person_revisions
            .get(&head.person_id)
            .is_some_and(|floor| head.person_revision >= *floor)
        && read.workspace.permissions.allows_read()
        && fence
            .workspace_auth_epochs
            .get(&(head.person_id, read.workspace_id))
            .is_some_and(|floor| read.workspace.workspace_auth_epoch >= *floor)
        && fence
            .allowance_generations
            .get(&read.workspace_id)
            .is_some_and(|floor| read.workspace.allowance_generation >= *floor)
}

/// True when only the read's workspace floors can have cut it: its key and
/// organization and person floors all still hold.
fn fence_admits_head(read: &ReadReleaseFence, fence: &AuthorityFenceState) -> bool {
    let head = &read.head;
    !fence.removed_kids.contains(&head.kid)
        && fence
            .organization_revision
            .is_some_and(|floor| head.organization_revision >= floor)
        && fence
            .person_revisions
            .get(&head.person_id)
            .is_some_and(|floor| head.person_revision >= *floor)
}

fn epoch_of(grant: &ConnectionGrant) -> AuthorityFeedEpoch {
    grant.head.feed_epoch
}

fn grant_revisions(grant: &ConnectionGrant) -> (i64, i64) {
    (grant.head.organization_revision, grant.head.person_revision)
}

const GRANT_REACH: &[&str] = &[
    "a read admitted",
    "a read of a workspace outside the grant refused",
    "a read of a write-only workspace refused",
    "a read refused after the organization floor moved",
    "a read refused after the person floor moved",
    "a read refused after the workspace epoch moved",
    "a read refused after the allowance moved",
    "a read refused after its key was removed",
    "a read refused while the feed is unavailable",
    "a read refused at the ticket's expiry",
    "a read refused after the identity was replaced",
    "a refresh for another identity refused",
    "a refresh for the same identity installed",
    "an admitted read released",
    "an admitted read cut at release",
    "an admitted read cut after its workspace floor moved",
    "a read admitted before a refresh kept its own fence",
];

/// Admission, refresh and release over runs of authority changes.
#[test]
fn reads_follow_the_grant_and_the_fences_at_admission_and_release() {
    let mut reach = ReachTracker::new(GRANT_REACH);
    hegel::Hegel::new(|tc| grant_follows_the_rule(&tc, &mut reach))
        .settings(campaign_settings("connection grant", 600))
        .run();
    reach.assert_all_reached();
}

fn drawn_claims(tc: &TestCase) -> TicketClaims {
    let mut claims = base_claims();
    // Mostly the connection's own identity, sometimes another.
    if tc.draw(gs::integers::<u8>().max_value(3)) == 0 {
        match tc.draw(gs::integers::<u8>().max_value(2)) {
            0 => claims.person = 1,
            1 => claims.organization = 1,
            _ => claims.machine = 1,
        }
    }
    let count = tc.draw(gs::integers::<usize>().min_value(1).max_value(3));
    claims.grants = (0..count)
        .map(|_| {
            (
                tc.draw(gs::integers::<u8>().max_value(WORKSPACES - 1)),
                tc.draw(gs::integers::<u8>().min_value(1).max_value(3)),
                drawn_captured(tc),
                drawn_captured(tc),
            )
        })
        .collect();
    claims.ttl_ms = tc.draw(gs::integers::<u64>().min_value(1).max_value(300_000));
    claims.organization_revision = i64::try_from(drawn_captured(tc)).unwrap();
    claims.person_revision = i64::try_from(drawn_captured(tc)).unwrap();
    claims
}

/// A captured revision or generation: mostly at or above the starting
/// floor of 5, so reads are admitted and later cut, sometimes one below.
fn drawn_captured(tc: &TestCase) -> u64 {
    match tc.draw(gs::integers::<u8>().max_value(5)) {
        0 => 4,
        draw => 4 + u64::from(draw.min(3)),
    }
}

fn grant_follows_the_rule(tc: &TestCase, reach: &mut ReachTracker) {
    let mut fence = base_fence();
    let mut now = ISSUED_AT;
    let mut grant: Option<ConnectionGrant> = None;
    let mut generation = 0;
    // Each admitted read's fence and whether its release has been cut.
    let mut reads: Vec<(ReadReleaseFence, bool)> = Vec::new();
    let steps = tc.draw(gs::integers::<usize>().min_value(1).max_value(20));
    for _ in 0..steps {
        match tc.draw(gs::integers::<u8>().max_value(9)) {
            0 | 1 => {
                generation += 1;
                let incoming =
                    ConnectionGrant::capture(&verified(&drawn_claims(tc)), epoch(0), 1, generation);
                let same_identity = grant.as_ref().is_none_or(|previous| {
                    (
                        previous.person_id(),
                        previous.organization_id(),
                        previous.machine_id(),
                    ) == (
                        incoming.person_id(),
                        incoming.organization_id(),
                        incoming.machine_id(),
                    )
                });
                let verdict = install_or_refresh(grant.as_ref(), incoming.clone());
                if same_identity {
                    assert_eq!(verdict.as_ref(), Ok(&incoming));
                    if grant.is_some() {
                        reach.mark("a refresh for the same identity installed");
                        if !reads.is_empty() {
                            reach.mark("a read admitted before a refresh kept its own fence");
                        }
                    }
                    grant = verdict.ok();
                } else {
                    assert_eq!(verdict, Err(TicketRefusalReason::RefreshIdentityMismatch));
                    reach.mark("a refresh for another identity refused");
                }
            }
            2 | 3 => {
                let target = workspace(tc.draw(gs::integers::<u8>().max_value(WORKSPACES - 1)));
                admit_step(grant.as_ref(), &target, &fence, now, &mut reads, reach);
            }
            4 => {
                let floor = fence.organization_revision.unwrap_or(5) + 1;
                fence.organization_revision = Some(floor);
            }
            5 => {
                let who = person(tc.draw(gs::integers::<u8>().max_value(1)));
                *fence.person_revisions.entry(who).or_insert(5) += 1;
            }
            6 => {
                // Mostly a workspace a read is open on, so moving its floor
                // must cut that read at its next release.
                let open = reads.iter().filter(|(_, cut)| !cut).count();
                let target = if open > 0 && tc.draw(gs::booleans()) {
                    let pick = tc.draw(gs::integers::<usize>().max_value(open - 1));
                    reads
                        .iter()
                        .filter(|(_, cut)| !cut)
                        .nth(pick)
                        .map_or(workspace(0), |(read, _)| read.workspace_id())
                } else {
                    workspace(tc.draw(gs::integers::<u8>().max_value(WORKSPACES - 1)))
                };
                if tc.draw(gs::booleans()) {
                    *fence.allowance_generations.entry(target).or_insert(5) += 1;
                } else {
                    *fence
                        .workspace_auth_epochs
                        .entry((person(0), target))
                        .or_insert(5) += 1;
                }
            }
            7 => match tc.draw(gs::integers::<u8>().max_value(2)) {
                0 => {
                    fence.removed_kids.insert(kid(0));
                }
                1 => fence.feed_epoch = None,
                _ => fence.daemon_identity_generation += 1,
            },
            _ => now += tc.draw(gs::integers::<u64>().max_value(120_000)),
        }
        release_every_read(&fence, now, &mut reads, reach);
    }
}

fn admit_step(
    grant: Option<&ConnectionGrant>,
    target: &WorkspaceId,
    fence: &AuthorityFenceState,
    now: u64,
    reads: &mut Vec<(ReadReleaseFence, bool)>,
    reach: &mut ReachTracker,
) {
    let verdict = admit_read(grant, target, fence, now);
    let Some(grant) = grant else {
        assert_eq!(verdict, Err(ReadAdmissionRefusal::TicketRequired));
        return;
    };
    let expected = rule_admits(grant, target, fence, now);
    assert_eq!(verdict.map(|_| ()), expected);
    match verdict {
        Ok(read) => {
            // A read admitted now is released now.
            assert_eq!(try_release(&read, fence, now), Ok(()));
            assert_eq!(read.grant_generation(), grant.grant_generation());
            reads.push((read, false));
            reach.mark("a read admitted");
        }
        Err(refusal) => mark_refusal(grant, target, fence, now, refusal, reach),
    }
}

fn mark_refusal(
    grant: &ConnectionGrant,
    target: &WorkspaceId,
    fence: &AuthorityFenceState,
    now: u64,
    refusal: ReadAdmissionRefusal,
    reach: &mut ReachTracker,
) {
    if refusal == ReadAdmissionRefusal::IdentityNotCurrent {
        reach.mark("a read refused after the identity was replaced");
        return;
    }
    let Some(captured) = grant.workspace(target) else {
        reach.mark("a read of a workspace outside the grant refused");
        return;
    };
    let (organization_revision, person_revision) = grant_revisions(grant);
    if fence.feed_epoch.is_none() {
        reach.mark("a read refused while the feed is unavailable");
    } else if now >= grant.expires_at_ms() {
        reach.mark("a read refused at the ticket's expiry");
    } else if fence.removed_kids.contains(&grant.kid()) {
        reach.mark("a read refused after its key was removed");
    } else if fence.organization_revision > Some(organization_revision) {
        reach.mark("a read refused after the organization floor moved");
    } else if fence.person_revisions.get(&grant.person_id()) > Some(&person_revision) {
        reach.mark("a read refused after the person floor moved");
    } else if !captured.permissions.allows_read() {
        reach.mark("a read of a write-only workspace refused");
    } else if fence.allowance_generations.get(target) > Some(&captured.allowance_generation) {
        reach.mark("a read refused after the allowance moved");
    } else {
        reach.mark("a read refused after the workspace epoch moved");
    }
}

/// Every read admitted so far: released while its own captured fence holds,
/// and never again once cut, whatever a refresh installed since.
fn release_every_read(
    fence: &AuthorityFenceState,
    now: u64,
    reads: &mut [(ReadReleaseFence, bool)],
    reach: &mut ReachTracker,
) {
    for (read, cut) in reads.iter_mut() {
        let verdict = try_release(read, fence, now);
        assert_eq!(
            verdict.is_ok(),
            rule_releases(read, fence, now),
            "release of {read:?} at {now} against the rule"
        );
        if *cut {
            assert!(verdict.is_err(), "a cut read released again");
            continue;
        }
        match verdict {
            Ok(()) => reach.mark("an admitted read released"),
            Err(reason) => {
                *cut = true;
                reach.mark("an admitted read cut at release");
                if reason == ReleaseCutReason::AuthorityRevoked && fence_admits_head(read, fence) {
                    reach.mark("an admitted read cut after its workspace floor moved");
                }
            }
        }
    }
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
