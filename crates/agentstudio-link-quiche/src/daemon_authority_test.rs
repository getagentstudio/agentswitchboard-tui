use std::sync::Arc;

use agentstudio_link_core::{AuthorityFeedEpoch, AuthorityFenceState};
use uuid::Uuid;
use workspace_capability_ticket::{MachineId, OrganizationId, ValidatedTicketKeySet};

use super::DaemonAuthority;
use crate::link_clock::ManualLinkClock;

fn v7(tag: u8) -> [u8; 16] {
    let mut bytes = [tag; 16];
    bytes[6] = 0x70 | (tag & 0x0f);
    bytes[8] = 0x80 | (tag & 0x3f);
    bytes
}

fn fail_closed_authority() -> DaemonAuthority {
    DaemonAuthority::new(
        Arc::new(ManualLinkClock::at_unix_ms(1_000)),
        MachineId::from_bytes(v7(0x41)).unwrap(),
        OrganizationId::from_bytes(v7(0x31)).unwrap(),
        ValidatedTicketKeySet::try_new(0, []).unwrap(),
        AuthorityFenceState {
            daemon_identity_generation: 3,
            ..AuthorityFenceState::default()
        },
    )
}

#[test]
fn update_authority_changes_keys_and_fences_together_and_wakes_once() {
    // Arrange: a daemon still waiting for Central's feed, and a connection watching it.
    let authority = fail_closed_authority();
    let mut wake = authority.subscribe();
    let epoch = AuthorityFeedEpoch::new(Uuid::from_bytes(v7(0x71))).unwrap();

    // Act: one feed change installs a new key set generation and opens the feed.
    authority.update_authority(|key_set, fence| {
        *key_set = ValidatedTicketKeySet::try_new(9, []).unwrap();
        fence.feed_epoch = Some(epoch);
        fence.organization_revision = Some(4);
    });

    // Assert: both halves landed, the daemon's own identity generation is untouched, and the
    // watching connection was woken exactly once.
    assert_eq!(authority.key_set().generation(), 9);
    let fence = authority.fence();
    assert_eq!(fence.feed_epoch, Some(epoch));
    assert_eq!(fence.organization_revision, Some(4));
    assert_eq!(fence.daemon_identity_generation, 3);
    assert!(wake.has_changed().unwrap());
    assert_eq!(*wake.borrow_and_update(), 1);
}
