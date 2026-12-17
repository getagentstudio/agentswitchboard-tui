//! One sync session against the order Central sends it in (`sessions/DEL-23`): nothing is
//! admitted before Ready, a live push lands at once, and every break of the order ends the
//! session fenced. The frame builders here are shared with the Machine-Link driver's tests.

use std::sync::Arc;

use agentstudio_link_quiche::ManualLinkClock;
use base64::Engine as _;
use central_link_protocol::ticket_authority_feed::{
    AuthorityDelta, AuthorityFloor, PublishedKeyState, PublishedTicketKey, RevocationPush,
    RevocationSyncChunk, RevocationSyncReady, TicketAuthorityRefusal, TicketAuthorityRefused,
};
use workspace_capability_ticket::{MachineId, OrganizationId, PersonId, WorkspaceId};

use super::*;

pub(crate) fn v7_text(tag: u8, index: u8) -> String {
    let mut bytes = [tag; 16];
    bytes[0] = index;
    bytes[6] = 0x70 | (tag & 0x0f);
    bytes[8] = 0x80 | (tag & 0x3f);
    Uuid::from_bytes(bytes).hyphenated().to_string()
}

pub(crate) fn sync_id(index: u8) -> TicketAuthoritySyncId {
    v7_text(0x73, index).parse().unwrap()
}

pub(crate) fn person() -> PersonId {
    v7_text(0x21, 0).parse().unwrap()
}

pub(crate) fn workspace() -> WorkspaceId {
    v7_text(0x55, 0).parse().unwrap()
}

pub(crate) fn membership(epoch: u64, reads_sessions: bool) -> AuthorityFloor {
    AuthorityFloor::Membership {
        person_id: v7_text(0x21, 0).parse().unwrap(),
        workspace_id: v7_text(0x55, 0).parse().unwrap(),
        workspace_auth_epoch: epoch,
        reads_sessions,
    }
}

/// The one-chunk snapshot every case starts from: an active key, the organization, the
/// person, the person's membership of the workspace and the machine's allowance into it.
pub(crate) fn whole_snapshot(sync: &TicketAuthoritySyncId) -> RevocationSyncChunk {
    RevocationSyncChunk {
        sync_id: sync.clone(),
        snapshot_seq: 40,
        chunk_index: 0,
        is_last_chunk: true,
        ticket_keys: vec![PublishedTicketKey {
            kid: v7_text(0x61, 0).parse().unwrap(),
            lifecycle: PublishedKeyState::Active,
            public_key: base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([7_u8; 1952]),
        }],
        floors: vec![
            AuthorityFloor::Organization {
                revision: 1,
                admits: true,
            },
            AuthorityFloor::Person {
                person_id: v7_text(0x21, 0).parse().unwrap(),
                revision: 1,
                admits: true,
            },
            membership(1, true),
            AuthorityFloor::Allowance {
                workspace_id: v7_text(0x55, 0).parse().unwrap(),
                allowance_generation: 1,
                active: true,
            },
        ],
    }
}

pub(crate) fn push(
    sync: &TicketAuthoritySyncId,
    stream_seq: u64,
    delta: AuthorityDelta,
) -> TicketAuthorityFeedFrame {
    TicketAuthorityFeedFrame::Push(RevocationPush {
        sync_id: sync.clone(),
        stream_seq,
        delta,
    })
}

pub(crate) fn ready(
    sync: &TicketAuthoritySyncId,
    last_stream_seq: u64,
) -> TicketAuthorityFeedFrame {
    TicketAuthorityFeedFrame::Ready(RevocationSyncReady {
        sync_id: sync.clone(),
        last_stream_seq,
        ready_durable_seq: 41,
    })
}

fn epoch_of(sync: &TicketAuthoritySyncId) -> AuthorityFeedEpoch {
    AuthorityFeedEpoch::new(Uuid::parse_str(sync.as_str()).unwrap()).unwrap()
}

fn published(outcome: FeedOutcome) -> (PublishedAuthority, bool) {
    match outcome {
        FeedOutcome::Publish {
            authority,
            became_ready,
        } => (authority, became_ready),
        other => panic!("expected a publish, got {other:?}"),
    }
}

fn violation(outcome: FeedOutcome) -> FeedViolation {
    match outcome {
        FeedOutcome::FailClosed(violation) => violation,
        other => panic!("expected the session to end fenced, got {other:?}"),
    }
}

#[test]
fn nothing_is_admitted_until_ready_and_then_the_snapshot_and_its_catch_up_land_together() {
    // Arrange
    let sync = sync_id(0);
    let mut feed = CentralAuthorityFeed::subscribed(sync.clone());

    // Act: the snapshot, one catch-up push raising the membership, then Ready.
    let after_snapshot = feed.apply(TicketAuthorityFeedFrame::SyncChunk(whole_snapshot(&sync)));
    let after_catch_up = feed.apply(push(
        &sync,
        1,
        AuthorityDelta::Floor {
            floor: membership(2, true),
        },
    ));
    let (authority, became_ready) = published(feed.apply(ready(&sync, 1)));

    // Assert: held until Ready; then one authority under the session's own epoch, with the
    // catch-up applied and the key set at the snapshot's sequence plus one change.
    assert_eq!(after_snapshot, FeedOutcome::Pending);
    assert_eq!(after_catch_up, FeedOutcome::Pending);
    assert!(became_ready);
    assert!(feed.is_ready());
    assert_eq!(authority.fence.feed_epoch, Some(epoch_of(&sync)));
    assert_eq!(
        authority
            .fence
            .workspace_auth_epochs
            .get(&(person(), workspace())),
        Some(&2)
    );
    assert_eq!(authority.fence.organization_revision, Some(1));
    assert_eq!(authority.key_set.len(), 1);
    assert_eq!(authority.key_set.generation(), 41);
}

#[test]
fn a_live_push_lands_at_once_and_a_gap_after_it_ends_the_session() {
    // Arrange: a ready session.
    let sync = sync_id(0);
    let mut feed = CentralAuthorityFeed::subscribed(sync.clone());
    feed.apply(TicketAuthorityFeedFrame::SyncChunk(whole_snapshot(&sync)));
    published(feed.apply(ready(&sync, 0)));

    // Act: push 1 withdraws the membership; push 3 skips push 2.
    let (withdrawn, became_ready) = published(feed.apply(push(
        &sync,
        1,
        AuthorityDelta::Floor {
            floor: membership(2, false),
        },
    )));
    let gap = violation(feed.apply(push(
        &sync,
        3,
        AuthorityDelta::Floor {
            floor: membership(3, true),
        },
    )));
    let after_close = feed.apply(push(
        &sync,
        2,
        AuthorityDelta::Floor {
            floor: membership(3, true),
        },
    ));

    // Assert
    assert!(!became_ready);
    assert_eq!(
        withdrawn
            .fence
            .workspace_auth_epochs
            .get(&(person(), workspace())),
        None
    );
    assert_eq!(
        gap,
        FeedViolation::StreamSeqGap {
            expected: 2,
            got: 3
        }
    );
    assert_eq!(
        after_close,
        FeedOutcome::Pending,
        "a closed session takes nothing"
    );
}

#[test]
fn every_break_of_the_sessions_order_ends_it_fenced() {
    // Arrange
    let sync = sync_id(0);
    let other = sync_id(1);
    let fresh = || CentralAuthorityFeed::subscribed(sync.clone());
    let mut second_chunk = whole_snapshot(&sync);
    second_chunk.chunk_index = 1;
    let mut unfinished = whole_snapshot(&sync);
    unfinished.is_last_chunk = false;
    let mut late_keys = whole_snapshot(&sync);
    late_keys.chunk_index = 1;
    let mut over_cap = whole_snapshot(&sync);
    over_cap.floors = vec![membership(1, true); MAX_AUTHORITY_FLOORS_PER_CHUNK + 1];

    // Act
    let cases = [
        (
            "another session's frame",
            fresh().apply(TicketAuthorityFeedFrame::SyncChunk(whole_snapshot(&other))),
        ),
        (
            "refused",
            fresh().apply(TicketAuthorityFeedFrame::Refused(TicketAuthorityRefused {
                sync_id: sync.clone(),
                reason: TicketAuthorityRefusal::NotPermitted {},
            })),
        ),
        (
            "chunk 1 first",
            fresh().apply(TicketAuthorityFeedFrame::SyncChunk(second_chunk)),
        ),
        ("ready before any chunk", fresh().apply(ready(&sync, 0))),
        ("over the floor cap", {
            fresh().apply(TicketAuthorityFeedFrame::SyncChunk(over_cap))
        }),
        ("a push inside the snapshot", {
            let mut feed = fresh();
            feed.apply(TicketAuthorityFeedFrame::SyncChunk(unfinished));
            feed.apply(push(
                &sync,
                1,
                AuthorityDelta::Floor {
                    floor: membership(2, true),
                },
            ))
        }),
        ("ready naming a push never sent", {
            let mut feed = fresh();
            feed.apply(TicketAuthorityFeedFrame::SyncChunk(whole_snapshot(&sync)));
            feed.apply(ready(&sync, 2))
        }),
        ("keys outside the first chunk", {
            let mut feed = fresh();
            let mut first = whole_snapshot(&sync);
            first.is_last_chunk = false;
            feed.apply(TicketAuthorityFeedFrame::SyncChunk(first));
            feed.apply(TicketAuthorityFeedFrame::SyncChunk(late_keys))
        }),
    ];

    // Assert
    let ended: Vec<(&str, FeedViolation)> = cases
        .into_iter()
        .map(|(name, outcome)| (name, violation(outcome)))
        .collect();
    assert_eq!(
        ended,
        vec![
            ("another session's frame", FeedViolation::SyncIdMismatch),
            ("refused", FeedViolation::Refused("not-permitted")),
            (
                "chunk 1 first",
                FeedViolation::ChunkOutOfOrder {
                    expected: 0,
                    got: 1
                }
            ),
            ("ready before any chunk", FeedViolation::ReadyBeforeSnapshot),
            ("over the floor cap", FeedViolation::ChunkOverCap),
            (
                "a push inside the snapshot",
                FeedViolation::PushBeforeSnapshot
            ),
            (
                "ready naming a push never sent",
                FeedViolation::ReadyCountMismatch {
                    named: 2,
                    received: 0
                }
            ),
            (
                "keys outside the first chunk",
                FeedViolation::KeysOutsideFirstChunk
            ),
        ]
    );
}

fn v7_bytes(tag: u8) -> [u8; 16] {
    *Uuid::parse_str(&v7_text(tag, 0)).unwrap().as_bytes()
}

#[test]
fn installing_keeps_the_daemons_identity_and_failing_closed_takes_the_epoch_away() {
    // Arrange: a daemon serving identity generation 3, still fenced.
    let authority = DaemonAuthority::new(
        Arc::new(ManualLinkClock::at_unix_ms(1_000)),
        MachineId::from_bytes(v7_bytes(0x41)).unwrap(),
        OrganizationId::from_bytes(v7_bytes(0x31)).unwrap(),
        ValidatedTicketKeySet::try_new(0, []).unwrap(),
        AuthorityFenceState {
            daemon_identity_generation: 3,
            ..AuthorityFenceState::default()
        },
    );
    let sync = sync_id(0);
    let mut feed = CentralAuthorityFeed::subscribed(sync.clone());
    feed.apply(TicketAuthorityFeedFrame::SyncChunk(whole_snapshot(&sync)));
    let (ready_authority, _) = published(feed.apply(ready(&sync, 0)));

    // Act
    ready_authority.install_into(&authority);
    let installed = authority.fence();
    let installed_keys = authority.key_set().len();
    fail_closed(&authority);
    let fenced = authority.fence();

    // Assert
    assert_eq!(installed.feed_epoch, Some(epoch_of(&sync)));
    assert_eq!(installed.daemon_identity_generation, 3);
    assert_eq!(installed_keys, 1);
    assert_eq!(fenced.feed_epoch, None);
    assert_eq!(fenced.daemon_identity_generation, 3);
}
