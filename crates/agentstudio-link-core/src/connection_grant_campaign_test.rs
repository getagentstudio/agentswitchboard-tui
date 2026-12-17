//! The connection grant against its independent model
//! (`connection_grant_model_test`; R40, R2; pq-cryptography R4): random runs
//! of admissions, refreshes, fence advances, key removals, feed restarts,
//! identity replacements and clock moves. Every captured field and every
//! verdict is checked against the model; floor changes are steered from the
//! model's open reads; each reach label is marked only after the assertions
//! that establish what it names.

use std::collections::BTreeSet;

use hegel::TestCase;
use hegel::generators as gs;

use super::connection_grant_model_test::{
    FEED_EPOCH, ModelGrant, ModelRead, SERVING_GENERATION, assert_grant_captured,
    assert_read_captured,
};
use super::connection_grant_test::{
    ISSUED_AT, TicketClaims, WORKSPACES, base_claims, base_fence, epoch, kid, person, verified,
    workspace,
};
use super::*;
use agentstudio_test_support::{ReachTracker, campaign_settings};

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
    "a read cut by its own workspace's floor while a read of another workspace released",
    "a read admitted before a refresh kept its own fence",
];

/// Admission, refresh and release over runs of authority changes.
#[test]
fn reads_follow_the_grant_and_the_fences_at_admission_and_release() {
    let mut reach = ReachTracker::new(GRANT_REACH);
    hegel::Hegel::new(|tc| grant_follows_the_model(&tc, &mut reach))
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
    // Mostly the longest lifetime, so reads stay open across several steps;
    // sometimes any lifetime, down to one millisecond.
    claims.ttl_ms = if tc.draw(gs::integers::<u8>().max_value(3)) == 0 {
        tc.draw(gs::integers::<u64>().min_value(1).max_value(300_000))
    } else {
        300_000
    };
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

/// One read the run admitted: the subject's fence, the model's expectation
/// of it, and whether its release has been cut.
struct OpenRead {
    fence: ReadReleaseFence,
    model: ModelRead,
    cut: bool,
}

/// The run's state: the fences, the clock, the installed grant with its
/// model, and every read admitted so far.
struct GrantRun {
    fence: AuthorityFenceState,
    now: u64,
    grant: Option<(ConnectionGrant, ModelGrant)>,
    generation: u64,
    reads: Vec<OpenRead>,
}

fn grant_follows_the_model(tc: &TestCase, reach: &mut ReachTracker) {
    let mut run = GrantRun {
        fence: base_fence(),
        now: ISSUED_AT,
        grant: None,
        generation: 0,
        reads: Vec::new(),
    };
    let steps = tc.draw(gs::integers::<usize>().min_value(1).max_value(20));
    for _ in 0..steps {
        // Before any grant, mostly a ticket first: a read then is always
        // refused as ticket required, and that is drawn too.
        let ungranted = run.grant.is_none() && tc.draw(gs::integers::<u8>().max_value(3)) > 0;
        let step = if ungranted {
            0
        } else {
            tc.draw(gs::integers::<u8>().max_value(15))
        };
        match step {
            0 | 1 => refresh_step(tc, &mut run, reach),
            2..=6 => {
                let target = drawn_target(tc, &run);
                admit_step(&mut run, &target, reach);
            }
            7 => {
                let floor = run.fence.organization_revision.unwrap_or(5) + 1;
                run.fence.organization_revision = Some(floor);
            }
            8 => {
                let who = person(tc.draw(gs::integers::<u8>().max_value(1)));
                *run.fence.person_revisions.entry(who).or_insert(5) += 1;
            }
            9..=11 => workspace_floor_step(tc, &mut run),
            12 => match tc.draw(gs::integers::<u8>().max_value(2)) {
                0 => {
                    run.fence.removed_kids.insert(kid(0));
                }
                1 => run.fence.feed_epoch = None,
                _ => run.fence.daemon_identity_generation += 1,
            },
            _ => run.now += tc.draw(gs::integers::<u64>().max_value(120_000)),
        }
        release_every_read(&run.fence, run.now, &mut run.reads, reach);
    }
}

/// The workspace a read asks for: any of them, or mostly one the model's
/// grant names that no open read is on yet, so reads are open on more than
/// one workspace at once.
fn drawn_target(tc: &TestCase, run: &GrantRun) -> WorkspaceId {
    let open: BTreeSet<WorkspaceId> = run
        .reads
        .iter()
        .filter(|read| !read.cut)
        .map(|read| read.model.workspace)
        .collect();
    let granted: Vec<WorkspaceId> = run
        .grant
        .as_ref()
        .map(|(_, model)| model.workspaces.keys().copied().collect())
        .unwrap_or_default();
    let fresh: Vec<WorkspaceId> = granted
        .iter()
        .copied()
        .filter(|id| !open.contains(id))
        .collect();
    let candidates = if fresh.is_empty() { granted } else { fresh };
    if !candidates.is_empty() && tc.draw(gs::integers::<u8>().max_value(3)) > 0 {
        candidates[tc.draw(gs::integers::<usize>().max_value(candidates.len() - 1))]
    } else {
        workspace(tc.draw(gs::integers::<u8>().max_value(WORKSPACES - 1)))
    }
}

fn refresh_step(tc: &TestCase, run: &mut GrantRun, reach: &mut ReachTracker) {
    run.generation += 1;
    let claims = drawn_claims(tc);
    let model = ModelGrant::from_claims(&claims, run.generation);
    let incoming = ConnectionGrant::capture(
        &verified(&claims),
        epoch(FEED_EPOCH),
        SERVING_GENERATION,
        run.generation,
    );
    assert_grant_captured(&incoming, &model);
    let same_identity = run
        .grant
        .as_ref()
        .is_none_or(|(_, current)| current.same_identity(&model));
    let verdict = install_or_refresh(run.grant.as_ref().map(|(grant, _)| grant), incoming.clone());
    if !same_identity {
        assert_eq!(verdict, Err(TicketRefusalReason::RefreshIdentityMismatch));
        reach.mark("a refresh for another identity refused");
        return;
    }
    assert_eq!(verdict.as_ref(), Ok(&incoming));
    let refreshed = run.grant.is_some();
    run.grant = Some((incoming, model.clone()));
    if !refreshed {
        return;
    }
    reach.mark("a refresh for the same identity installed");
    // Each read admitted before the refresh and still open keeps exactly what
    // it was admitted under and releases by that, where the new grant says
    // otherwise too.
    let mut kept_its_own = false;
    for read in run.reads.iter().filter(|read| !read.cut) {
        assert!(read.model.grant.grant_generation < run.generation);
        assert_read_captured(&read.fence, &read.model);
        let released = try_release(&read.fence, &run.fence, run.now);
        assert_eq!(released.is_ok(), read.model.releases(&run.fence, run.now));
        let new_grant_differs = model.expires_at_ms != read.model.grant.expires_at_ms
            || model.workspaces.get(&read.model.workspace) != Some(&read.model.granted);
        kept_its_own |= released.is_ok() && new_grant_differs;
    }
    if kept_its_own {
        reach.mark("a read admitted before a refresh kept its own fence");
    }
}

fn admit_step(run: &mut GrantRun, target: &WorkspaceId, reach: &mut ReachTracker) {
    let verdict = admit_read(
        run.grant.as_ref().map(|(grant, _)| grant),
        target,
        &run.fence,
        run.now,
    );
    let Some((_, model)) = run.grant.as_ref() else {
        assert_eq!(verdict, Err(ReadAdmissionRefusal::TicketRequired));
        return;
    };
    let expected = model.admits(target, &run.fence, run.now);
    assert_eq!(
        verdict.as_ref().map(|_| ()).map_err(|refusal| *refusal),
        expected
    );
    match verdict {
        Ok(read) => {
            let read_model = ModelRead {
                grant: model.clone(),
                workspace: *target,
                granted: model.workspaces.get(target).copied().unwrap(),
            };
            assert_read_captured(&read, &read_model);
            // A read admitted now is released now.
            assert_eq!(try_release(&read, &run.fence, run.now), Ok(()));
            run.reads.push(OpenRead {
                fence: read,
                model: read_model,
                cut: false,
            });
            reach.mark("a read admitted");
        }
        Err(refusal) => mark_refusal(model, target, &run.fence, run.now, refusal, reach),
    }
}

/// Names a refusal the verdict assertion already checked, from the model.
fn mark_refusal(
    model: &ModelGrant,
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
    let Some(granted) = model.workspaces.get(target) else {
        reach.mark("a read of a workspace outside the grant refused");
        return;
    };
    if fence.feed_epoch.is_none() {
        reach.mark("a read refused while the feed is unavailable");
    } else if now >= model.expires_at_ms {
        reach.mark("a read refused at the ticket's expiry");
    } else if fence.removed_kids.contains(&model.kid) {
        reach.mark("a read refused after its key was removed");
    } else if fence.organization_revision > Some(model.organization_revision) {
        reach.mark("a read refused after the organization floor moved");
    } else if fence.person_revisions.get(&model.person) > Some(&model.person_revision) {
        reach.mark("a read refused after the person floor moved");
    } else if !granted.readable() {
        reach.mark("a read of a write-only workspace refused");
    } else if fence.allowance_generations.get(target) > Some(&granted.allowance) {
        reach.mark("a read refused after the allowance moved");
    } else {
        reach.mark("a read refused after the workspace epoch moved");
    }
}

/// Moves one workspace floor: mostly past what an open read captured for
/// its workspace, as the model holds it, so the move must cut that read and
/// no read of another workspace; otherwise one step up on any workspace.
fn workspace_floor_step(tc: &TestCase, run: &mut GrantRun) {
    let open: Vec<&ModelRead> = run
        .reads
        .iter()
        .filter(|read| !read.cut)
        .map(|read| &read.model)
        .collect();
    // Prefer a read some open read of another workspace sits beside.
    let beside_another: Vec<&ModelRead> = open
        .iter()
        .copied()
        .filter(|read| open.iter().any(|other| other.workspace != read.workspace))
        .collect();
    let targets = if beside_another.is_empty() {
        open
    } else {
        beside_another
    };
    let allowance = tc.draw(gs::booleans());
    if !targets.is_empty() && tc.draw(gs::integers::<u8>().max_value(3)) > 0 {
        let read = targets[tc.draw(gs::integers::<usize>().max_value(targets.len() - 1))];
        let (who, target) = (read.grant.person, read.workspace);
        if allowance {
            let floor = run.fence.allowance_generations.entry(target).or_insert(5);
            *floor = (*floor).max(read.granted.allowance + 1);
        } else {
            let floor = run
                .fence
                .workspace_auth_epochs
                .entry((who, target))
                .or_insert(5);
            *floor = (*floor).max(read.granted.auth_epoch + 1);
        }
        return;
    }
    let target = workspace(tc.draw(gs::integers::<u8>().max_value(WORKSPACES - 1)));
    if allowance {
        *run.fence.allowance_generations.entry(target).or_insert(5) += 1;
    } else {
        *run.fence
            .workspace_auth_epochs
            .entry((person(0), target))
            .or_insert(5) += 1;
    }
}

/// Every read admitted so far: released while its own model holds, and
/// never again once cut, whatever a refresh installed since.
fn release_every_read(
    fence: &AuthorityFenceState,
    now: u64,
    reads: &mut [OpenRead],
    reach: &mut ReachTracker,
) {
    let mut released_on = BTreeSet::new();
    let mut cut_by_own_floor = BTreeSet::new();
    for read in reads.iter_mut() {
        let verdict = try_release(&read.fence, fence, now);
        assert_eq!(
            verdict.is_ok(),
            read.model.releases(fence, now),
            "release of {:?} at {now} against the model",
            read.model
        );
        if read.cut {
            assert!(verdict.is_err(), "a cut read released again");
            continue;
        }
        match verdict {
            Ok(()) => {
                released_on.insert(read.model.workspace);
                reach.mark("an admitted read released");
            }
            Err(reason) => {
                read.cut = true;
                reach.mark("an admitted read cut at release");
                if read.model.own_floor_moved(fence, now) {
                    assert_eq!(reason, ReleaseCutReason::AuthorityRevoked);
                    cut_by_own_floor.insert(read.model.workspace);
                    reach.mark("an admitted read cut after its workspace floor moved");
                }
            }
        }
    }
    let another_released = cut_by_own_floor
        .iter()
        .any(|cut| released_on.iter().any(|released| released != cut));
    if another_released {
        reach.mark(
            "a read cut by its own workspace's floor while a read of another workspace released",
        );
    }
}
