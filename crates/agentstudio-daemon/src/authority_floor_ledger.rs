//! What Central's ticket authority feed has told this daemon so far (`sessions/DEL-23`, R58):
//! every authority floor with whether it still admits, and every published ticket signing key
//! with its lifecycle. Pure: no clock, no I/O.
//!
//! Floors only move forward. A value Central sends at or below the one held changes nothing,
//! so replaying a change the snapshot already reflects is harmless; at the same value a
//! withdrawal (`admits: false`) wins over an admission. A floor that no longer admits is left
//! out of the fences altogether, and a fence the daemon does not hold admits nothing.
//!
//! A retired or revoked key leaves the key set and joins `removed_kids` for good: a later
//! frame naming it again never brings it back.

use std::collections::{BTreeMap, BTreeSet};

use agentstudio_link_core::{AuthorityFeedEpoch, AuthorityFenceState};
use base64::Engine as _;
use central_link_protocol::ticket_authority_feed::{
    AuthorityDelta, AuthorityFloor, MAX_PUBLISHED_TICKET_KEYS, PublishedKeyState,
    PublishedTicketKey,
};
use workspace_capability_ticket::{
    KeyAlgorithm, KeyPurpose, KeyState, KeyValidationStatus, ML_DSA_65_PUBLIC_KEY_BYTES, PersonId,
    TicketKeyEntry, TicketKeyId, ValidatedTicketKeySet, WorkspaceId,
};

/// Why a feed value cannot be taken. None carries key bytes.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LedgerRefusal {
    #[error("{field} is not a canonical UUIDv7")]
    NotUuidV7 { field: &'static str },
    #[error("ticket key {kid} is not canonical unpadded base64url")]
    KeyNotBase64Url { kid: String },
    #[error("ticket key {kid} is not a 1,952-byte ML-DSA-65 public key")]
    KeyWrongLength { kid: String },
    #[error("ticket key {kid} was published twice with different bytes")]
    KeyRepublishedDifferently { kid: String },
    #[error("ticket key {kid} changed lifecycle but was never published")]
    KeyNeverPublished { kid: String },
    #[error("more than {MAX_PUBLISHED_TICKET_KEYS} ticket keys are published at once")]
    TooManyKeys,
    #[error("the ticket key set is refused: {0}")]
    KeySet(#[from] workspace_capability_ticket::TicketKeySetError),
}

/// One floor value and whether it still admits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Floor<Value> {
    value: Value,
    admits: bool,
}

impl<Value: Ord + Copy> Floor<Value> {
    /// Moves forward only: a higher value replaces, and at the same value a withdrawal wins.
    fn advance(slot: &mut Option<Self>, incoming: Self) {
        let replace = match slot {
            None => true,
            Some(held) => {
                incoming.value > held.value
                    || (incoming.value == held.value && held.admits && !incoming.admits)
            }
        };
        if replace {
            *slot = Some(incoming);
        }
    }

    fn admitted(slot: Option<&Self>) -> Option<Value> {
        slot.filter(|floor| floor.admits).map(|floor| floor.value)
    }
}

fn advance_keyed<Key: Ord, Value: Ord + Copy>(
    map: &mut BTreeMap<Key, Floor<Value>>,
    key: Key,
    incoming: Floor<Value>,
) {
    let mut slot = map.remove(&key);
    Floor::advance(&mut slot, incoming);
    if let Some(floor) = slot {
        map.insert(key, floor);
    }
}

/// A published key as the daemon holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct HeldKey {
    state: KeyState,
    public_key: Vec<u8>,
}

/// Everything the feed has said in one sync session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AuthorityLedger {
    organization: Option<Floor<i64>>,
    persons: BTreeMap<PersonId, Floor<i64>>,
    memberships: BTreeMap<(PersonId, WorkspaceId), Floor<u64>>,
    allowances: BTreeMap<WorkspaceId, Floor<u64>>,
    keys: BTreeMap<TicketKeyId, HeldKey>,
    removed_kids: BTreeSet<TicketKeyId>,
    /// The snapshot's sequence plus every change applied since: the key set's generation.
    generation: u64,
}

fn person_id(text: &str) -> Result<PersonId, LedgerRefusal> {
    text.parse()
        .map_err(|_| LedgerRefusal::NotUuidV7 { field: "person_id" })
}

fn workspace_id(text: &str) -> Result<WorkspaceId, LedgerRefusal> {
    text.parse().map_err(|_| LedgerRefusal::NotUuidV7 {
        field: "workspace_id",
    })
}

fn kid_of(text: &str) -> Result<TicketKeyId, LedgerRefusal> {
    text.parse()
        .map_err(|_| LedgerRefusal::NotUuidV7 { field: "kid" })
}

/// Decodes a published key: canonical unpadded base64url of exactly 1,952 bytes.
fn public_key_bytes(kid: &str, text: &str) -> Result<Vec<u8>, LedgerRefusal> {
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(text)
        .map_err(|_| LedgerRefusal::KeyNotBase64Url {
            kid: kid.to_owned(),
        })?;
    if bytes.len() != ML_DSA_65_PUBLIC_KEY_BYTES {
        return Err(LedgerRefusal::KeyWrongLength {
            kid: kid.to_owned(),
        });
    }
    Ok(bytes)
}

const fn key_state(lifecycle: PublishedKeyState) -> KeyState {
    match lifecycle {
        PublishedKeyState::Staged => KeyState::Staged,
        PublishedKeyState::Active => KeyState::Active,
        PublishedKeyState::Grace => KeyState::Grace,
    }
}

impl AuthorityLedger {
    /// An empty ledger for a snapshot taken at `snapshot_seq`.
    pub fn at_snapshot(snapshot_seq: u64) -> Self {
        Self {
            generation: snapshot_seq,
            ..Self::default()
        }
    }

    /// Takes one floor, as the snapshot or a change carries it.
    pub fn apply_floor(&mut self, floor: &AuthorityFloor) -> Result<(), LedgerRefusal> {
        match floor {
            AuthorityFloor::Organization { revision, admits } => {
                Floor::advance(
                    &mut self.organization,
                    Floor {
                        value: *revision,
                        admits: *admits,
                    },
                );
            }
            AuthorityFloor::Person {
                person_id: person,
                revision,
                admits,
            } => advance_keyed(
                &mut self.persons,
                person_id(person.as_str())?,
                Floor {
                    value: *revision,
                    admits: *admits,
                },
            ),
            AuthorityFloor::Membership {
                person_id: person,
                workspace_id: workspace,
                workspace_auth_epoch,
                reads_sessions,
            } => advance_keyed(
                &mut self.memberships,
                (
                    person_id(person.as_str())?,
                    workspace_id(workspace.as_str())?,
                ),
                Floor {
                    value: *workspace_auth_epoch,
                    admits: *reads_sessions,
                },
            ),
            AuthorityFloor::Allowance {
                workspace_id: workspace,
                allowance_generation,
                active,
            } => advance_keyed(
                &mut self.allowances,
                workspace_id(workspace.as_str())?,
                Floor {
                    value: *allowance_generation,
                    admits: *active,
                },
            ),
        }
        Ok(())
    }

    /// Takes one key the snapshot publishes.
    pub fn publish_key(&mut self, key: &PublishedTicketKey) -> Result<(), LedgerRefusal> {
        let kid = key.kid.as_str();
        let public_key = public_key_bytes(kid, &key.public_key)?;
        self.hold_key(kid_of(kid)?, kid, key_state(key.lifecycle), public_key)
    }

    fn hold_key(
        &mut self,
        kid: TicketKeyId,
        kid_text: &str,
        state: KeyState,
        public_key: Vec<u8>,
    ) -> Result<(), LedgerRefusal> {
        if self.removed_kids.contains(&kid) {
            // Removed for good; a late publication of it changes nothing.
            return Ok(());
        }
        if let Some(held) = self.keys.get(&kid)
            && held.public_key != public_key
        {
            return Err(LedgerRefusal::KeyRepublishedDifferently {
                kid: kid_text.to_owned(),
            });
        }
        if !self.keys.contains_key(&kid) && self.keys.len() >= MAX_PUBLISHED_TICKET_KEYS {
            return Err(LedgerRefusal::TooManyKeys);
        }
        self.keys.insert(kid, HeldKey { state, public_key });
        Ok(())
    }

    fn move_key(&mut self, kid_text: &str, state: KeyState) -> Result<(), LedgerRefusal> {
        let kid = kid_of(kid_text)?;
        if self.removed_kids.contains(&kid) {
            return Ok(());
        }
        let held = self
            .keys
            .get_mut(&kid)
            .ok_or_else(|| LedgerRefusal::KeyNeverPublished {
                kid: kid_text.to_owned(),
            })?;
        held.state = state;
        Ok(())
    }

    fn remove_key(&mut self, kid_text: &str) -> Result<(), LedgerRefusal> {
        let kid = kid_of(kid_text)?;
        self.keys.remove(&kid);
        self.removed_kids.insert(kid);
        Ok(())
    }

    /// Takes one numbered change; each change moves the key set's generation on by one.
    pub fn apply_delta(&mut self, delta: &AuthorityDelta) -> Result<(), LedgerRefusal> {
        match delta {
            AuthorityDelta::Floor { floor } => self.apply_floor(floor)?,
            AuthorityDelta::TicketKeyStaged { kid, public_key } => {
                let kid_text = kid.as_str();
                let bytes = public_key_bytes(kid_text, public_key)?;
                self.hold_key(kid_of(kid_text)?, kid_text, KeyState::Staged, bytes)?;
            }
            AuthorityDelta::TicketKeyActivated { kid } => {
                self.move_key(kid.as_str(), KeyState::Active)?;
            }
            AuthorityDelta::TicketKeyGraced { kid } => {
                self.move_key(kid.as_str(), KeyState::Grace)?;
            }
            AuthorityDelta::TicketKeyRetired { kid } | AuthorityDelta::TicketKeyRevoked { kid } => {
                self.remove_key(kid.as_str())?;
            }
        }
        self.generation = self.generation.saturating_add(1);
        Ok(())
    }

    /// The key set and fences this ledger stands for under `feed_epoch`. The fences'
    /// `daemon_identity_generation` is the caller's: the feed never says it.
    pub fn project(
        &self,
        feed_epoch: AuthorityFeedEpoch,
    ) -> Result<(ValidatedTicketKeySet, AuthorityFenceState), LedgerRefusal> {
        let entries = self.keys.iter().map(|(kid, held)| TicketKeyEntry {
            kid: *kid,
            algorithm: KeyAlgorithm::MlDsa65,
            purpose: KeyPurpose::WorkspaceCapabilityTicket,
            state: held.state,
            public_key: held.public_key.clone(),
            // Central derived each published key from its sealed seed (unwrap-and-derive)
            // and the link that carried it is authenticated as Central's.
            validation: KeyValidationStatus::ValidatedByUnwrapAndDerive,
        });
        let key_set = ValidatedTicketKeySet::try_new(self.generation, entries)?;
        let fence = AuthorityFenceState {
            feed_epoch: Some(feed_epoch),
            organization_revision: Floor::admitted(self.organization.as_ref()),
            person_revisions: self
                .persons
                .iter()
                .filter_map(|(id, floor)| Floor::admitted(Some(floor)).map(|value| (*id, value)))
                .collect(),
            workspace_auth_epochs: self
                .memberships
                .iter()
                .filter_map(|(id, floor)| Floor::admitted(Some(floor)).map(|value| (*id, value)))
                .collect(),
            allowance_generations: self
                .allowances
                .iter()
                .filter_map(|(id, floor)| Floor::admitted(Some(floor)).map(|value| (*id, value)))
                .collect(),
            removed_kids: self.removed_kids.clone(),
            daemon_identity_generation: 0,
        };
        Ok((key_set, fence))
    }
}

#[cfg(test)]
#[path = "authority_floor_ledger_test.rs"]
mod tests;
