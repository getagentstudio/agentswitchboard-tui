//! The ledger against Central's floor rule: values only move forward, a withdrawal at the
//! same value wins, a floor that no longer admits is absent from the fences, and a removed key
//! never returns. The property checks any sequence of one person's floors against a plain
//! fold that keeps the greatest value, preferring a withdrawal on a tie.

use central_link_protocol::ticket_authority_feed::{
    AuthorityDelta, AuthorityFloor, PublishedKeyState, PublishedTicketKey,
};
use hegel::TestCase;
use hegel::generators as gs;
use uuid::Uuid;

use super::*;
use agentstudio_test_support::{ReachTracker, campaign_settings};

fn v7_text(tag: u8, index: u8) -> String {
    let mut bytes = [tag; 16];
    bytes[0] = index;
    bytes[6] = 0x70 | (tag & 0x0f);
    bytes[8] = 0x80 | (tag & 0x3f);
    Uuid::from_bytes(bytes).hyphenated().to_string()
}

fn epoch() -> AuthorityFeedEpoch {
    AuthorityFeedEpoch::new(Uuid::parse_str(&v7_text(0x71, 0)).unwrap()).unwrap()
}

fn key_text(fill: u8, len: usize) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(vec![fill; len])
}

fn person_floor(revision: i64, admits: bool) -> AuthorityFloor {
    AuthorityFloor::Person {
        person_id: v7_text(0x21, 0).parse().unwrap(),
        revision,
        admits,
    }
}

fn person() -> PersonId {
    v7_text(0x21, 0).parse().unwrap()
}

#[test]
fn a_floor_moves_forward_only_and_a_withdrawal_takes_the_person_out_of_the_fences() {
    // Arrange
    let mut ledger = AuthorityLedger::at_snapshot(3);

    // Act: revision 5, a stale 4, then revision 5 withdrawn.
    ledger.apply_floor(&person_floor(5, true)).unwrap();
    ledger.apply_floor(&person_floor(4, true)).unwrap();
    let (_, admitted) = ledger.project(epoch()).unwrap();
    ledger.apply_floor(&person_floor(5, false)).unwrap();
    ledger.apply_floor(&person_floor(5, true)).unwrap();
    let (_, withdrawn) = ledger.project(epoch()).unwrap();

    // Assert: the stale value changed nothing; once withdrawn the same revision cannot
    // re-admit, and the fences hold no floor for the person, so nothing of theirs admits.
    assert_eq!(admitted.person_revisions.get(&person()), Some(&5));
    assert_eq!(admitted.feed_epoch, Some(epoch()));
    assert_eq!(withdrawn.person_revisions.get(&person()), None);
}

#[test]
fn each_floor_kind_lands_on_its_fence() {
    // Arrange
    let workspace: WorkspaceId = v7_text(0x55, 0).parse().unwrap();
    let mut ledger = AuthorityLedger::at_snapshot(1);

    // Act
    for floor in [
        AuthorityFloor::Organization {
            revision: 2,
            admits: true,
        },
        AuthorityFloor::Membership {
            person_id: v7_text(0x21, 0).parse().unwrap(),
            workspace_id: v7_text(0x55, 0).parse().unwrap(),
            workspace_auth_epoch: 6,
            reads_sessions: true,
        },
        AuthorityFloor::Allowance {
            workspace_id: v7_text(0x55, 0).parse().unwrap(),
            allowance_generation: 7,
            active: true,
        },
    ] {
        ledger.apply_floor(&floor).unwrap();
    }
    let (_, fence) = ledger.project(epoch()).unwrap();

    // Assert
    assert_eq!(fence.organization_revision, Some(2));
    assert_eq!(
        fence.workspace_auth_epochs.get(&(person(), workspace)),
        Some(&6)
    );
    assert_eq!(fence.allowance_generations.get(&workspace), Some(&7));
}

#[test]
fn a_revoked_key_leaves_the_set_for_good_and_each_change_moves_the_generation() {
    // Arrange: one active key from the snapshot at sequence 10.
    let kid = v7_text(0x61, 0);
    let mut ledger = AuthorityLedger::at_snapshot(10);
    ledger
        .publish_key(&PublishedTicketKey {
            kid: kid.parse().unwrap(),
            lifecycle: PublishedKeyState::Active,
            public_key: key_text(7, 1952),
        })
        .unwrap();
    let (before, _) = ledger.project(epoch()).unwrap();

    // Act: revoked, then a late staging of the same key.
    ledger
        .apply_delta(&AuthorityDelta::TicketKeyRevoked {
            kid: kid.parse().unwrap(),
        })
        .unwrap();
    ledger
        .apply_delta(&AuthorityDelta::TicketKeyStaged {
            kid: kid.parse().unwrap(),
            public_key: key_text(7, 1952),
        })
        .unwrap();
    let (after, fence) = ledger.project(epoch()).unwrap();

    // Assert
    let kid: TicketKeyId = kid.parse().unwrap();
    assert_eq!(before.len(), 1);
    assert_eq!(before.generation(), 10);
    assert!(after.is_empty());
    assert_eq!(after.generation(), 12);
    assert!(fence.removed_kids.contains(&kid));
}

#[test]
fn a_key_that_is_not_ml_dsa_65_or_not_canonical_base64url_is_refused() {
    // Arrange
    let kid = v7_text(0x61, 0);
    let key = |public_key: String| PublishedTicketKey {
        kid: kid.parse().unwrap(),
        lifecycle: PublishedKeyState::Active,
        public_key,
    };
    let padded = format!(
        "{}=",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([7_u8; 1951])
    );

    // Act
    let short = AuthorityLedger::default().publish_key(&key(key_text(7, 1951)));
    let standard = AuthorityLedger::default().publish_key(&key(
        base64::engine::general_purpose::STANDARD.encode([0xfb_u8; 1952]),
    ));
    let padded = AuthorityLedger::default().publish_key(&key(padded));

    // Assert
    assert!(matches!(short, Err(LedgerRefusal::KeyWrongLength { .. })));
    assert!(matches!(
        standard,
        Err(LedgerRefusal::KeyNotBase64Url { .. })
    ));
    assert!(matches!(padded, Err(LedgerRefusal::KeyNotBase64Url { .. })));
}

#[test]
fn a_lifecycle_change_for_a_key_never_published_is_refused() {
    let refused = AuthorityLedger::default().apply_delta(&AuthorityDelta::TicketKeyActivated {
        kid: v7_text(0x61, 3).parse().unwrap(),
    });

    assert!(matches!(
        refused,
        Err(LedgerRefusal::KeyNeverPublished { .. })
    ));
}

const FLOOR_REACH: &[&str] = &[
    "a stale value arrived after a newer one",
    "a withdrawal won a tie",
    "the person ended withdrawn",
    "the person ended admitted",
];

/// The model: the greatest value seen, a withdrawal preferred on a tie.
fn model_floor(floors: &[(i64, bool)]) -> Option<(i64, bool)> {
    floors
        .iter()
        .copied()
        .fold(None, |held, incoming| match held {
            None => Some(incoming),
            Some(held) if incoming.0 > held.0 => Some(incoming),
            Some(held) if incoming.0 == held.0 && held.1 && !incoming.1 => Some(incoming),
            Some(held) => Some(held),
        })
}

fn person_floors_match_the_model(tc: &TestCase, reach: &mut ReachTracker) {
    let len = tc.draw(gs::integers::<usize>().min_value(1).max_value(12));
    let floors: Vec<(i64, bool)> = (0..len)
        .map(|_| {
            (
                tc.draw(gs::integers::<i64>().min_value(0).max_value(6)),
                tc.draw(gs::booleans()),
            )
        })
        .collect();
    let mut ledger = AuthorityLedger::default();
    for (revision, admits) in &floors {
        ledger
            .apply_floor(&person_floor(*revision, *admits))
            .unwrap();
    }
    let (_, fence) = ledger.project(epoch()).unwrap();
    let model = model_floor(&floors);

    let expected = model.filter(|(_, admits)| *admits).map(|(value, _)| value);
    assert_eq!(fence.person_revisions.get(&person()).copied(), expected);

    if floors.windows(2).any(|pair| pair[1].0 < pair[0].0) {
        reach.mark("a stale value arrived after a newer one");
    }
    if floors
        .windows(2)
        .any(|pair| pair[1].0 == pair[0].0 && pair[0].1 && !pair[1].1)
    {
        reach.mark("a withdrawal won a tie");
    }
    match expected {
        Some(_) => reach.mark("the person ended admitted"),
        None => reach.mark("the person ended withdrawn"),
    }
}

#[test]
fn any_sequence_of_a_persons_floors_matches_the_forward_only_model() {
    let mut reach = ReachTracker::new(FLOOR_REACH);
    hegel::Hegel::new(|tc| person_floors_match_the_model(&tc, &mut reach))
        .settings(campaign_settings("authority floor ledger", 300))
        .run();
    reach.assert_all_reached();
}
