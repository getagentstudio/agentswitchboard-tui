//! Central's durable directory feed of daemon identities, as the gateway
//! holds it (R40; pq-cryptography R5, M9): a snapshot, then ordered
//! whole-record deltas. The gateway dials only an address and ML-DSA-65 key
//! this feed gave it for that machine, and only while the feed is ready, the
//! machine is ready, the record is the machine's current generation, and the
//! record has not passed its `not_after`.
//!
//! Pure: records in, decisions out; the caller passes its UTC clock reading.
//! Any cursor gap, malformed record or generation that does not grow puts
//! the machine (on a gap, every machine) into `Syncing`, which only a fresh
//! snapshot clears.

use std::collections::BTreeMap;
use std::net::SocketAddr;

use uuid::{Uuid, Variant};
use workspace_capability_ticket::{MachineId, OrganizationId};

/// The raw length of an ML-DSA-65 public key (FIPS 204).
pub const ML_DSA_65_PUBLIC_KEY_BYTES: usize =
    workspace_capability_ticket::ML_DSA_65_PUBLIC_KEY_BYTES;

/// The signature algorithm of a daemon identity key. ML-DSA-65 is the only
/// one the introduction accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PeerIdentityAlgorithm {
    MlDsa65,
}

/// One directory row as the feed delivers it: untrusted until
/// `PeerIdentity::try_from` has checked it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerIdentityRecord {
    pub algorithm: PeerIdentityAlgorithm,
    pub public_key: Vec<u8>,
    pub identity_key_id: Uuid,
    pub generation: u64,
    pub machine_id: Uuid,
    pub organization_id: Uuid,
    pub address: SocketAddr,
    pub not_after_unix_ms: u64,
}

/// A checked daemon identity: the address to dial and the key the far end
/// must prove it holds, for one generation of one machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerIdentity {
    algorithm: PeerIdentityAlgorithm,
    public_key: Box<[u8; ML_DSA_65_PUBLIC_KEY_BYTES]>,
    identity_key_id: Uuid,
    generation: u64,
    machine_id: MachineId,
    organization_id: OrganizationId,
    address: SocketAddr,
    not_after_unix_ms: u64,
}

/// Why a directory row is not a daemon identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MalformedPeerIdentity {
    #[error("the machine id is not a UUIDv7")]
    MachineId,
    #[error("the organization id is not a UUIDv7")]
    OrganizationId,
    #[error("the identity key id is not a UUIDv7")]
    IdentityKeyId,
    #[error("the public key is {len} bytes, not an ML-DSA-65 key's 1,952")]
    PublicKeyLength { len: usize },
}

fn is_uuid_v7(id: &Uuid) -> bool {
    id.get_version_num() == 7 && id.get_variant() == Variant::RFC4122
}

impl TryFrom<PeerIdentityRecord> for PeerIdentity {
    type Error = MalformedPeerIdentity;

    fn try_from(record: PeerIdentityRecord) -> Result<Self, Self::Error> {
        let machine_id = MachineId::from_bytes(*record.machine_id.as_bytes())
            .map_err(|_| MalformedPeerIdentity::MachineId)?;
        let organization_id = OrganizationId::from_bytes(*record.organization_id.as_bytes())
            .map_err(|_| MalformedPeerIdentity::OrganizationId)?;
        if !is_uuid_v7(&record.identity_key_id) {
            return Err(MalformedPeerIdentity::IdentityKeyId);
        }
        let len = record.public_key.len();
        let public_key = record
            .public_key
            .into_boxed_slice()
            .try_into()
            .map_err(|_| MalformedPeerIdentity::PublicKeyLength { len })?;
        Ok(Self {
            algorithm: record.algorithm,
            public_key,
            identity_key_id: record.identity_key_id,
            generation: record.generation,
            machine_id,
            organization_id,
            address: record.address,
            not_after_unix_ms: record.not_after_unix_ms,
        })
    }
}

impl PeerIdentity {
    pub fn algorithm(&self) -> PeerIdentityAlgorithm {
        self.algorithm
    }
    pub fn public_key(&self) -> &[u8; ML_DSA_65_PUBLIC_KEY_BYTES] {
        &self.public_key
    }
    pub fn identity_key_id(&self) -> Uuid {
        self.identity_key_id
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn machine_id(&self) -> MachineId {
        self.machine_id
    }
    pub fn organization_id(&self) -> OrganizationId {
        self.organization_id
    }
    pub fn address(&self) -> SocketAddr {
        self.address
    }
    pub fn not_after_unix_ms(&self) -> u64 {
        self.not_after_unix_ms
    }
}

/// One event of Central's directory feed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DirectoryFeedEvent {
    PeerLeaseRenewed {
        cursor: u64,
        machine_id: MachineId,
        generation: u64,
        identity_key_id: Uuid,
        not_after_unix_ms: u64,
    },
    PeerWithdrawn {
        cursor: u64,
        machine_id: MachineId,
    },
    /// Every machine's current record, as of `cursor`.
    Snapshot {
        cursor: u64,
        records: Vec<PeerIdentityRecord>,
    },
    /// One machine's whole new record, at the next cursor.
    PeerIdentityChanged {
        cursor: u64,
        record: PeerIdentityRecord,
    },
}

/// Why the gateway may not dial, present to, or keep using a pinned identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PeerIdentityNotCurrent {
    #[error("the directory feed has no snapshot")]
    FeedNotReady,
    #[error("machine {machine_id} is syncing")]
    MachineSyncing { machine_id: MachineId },
    #[error("machine {machine_id} is not in the directory")]
    UnknownMachine { machine_id: MachineId },
    #[error("generation {pinned_generation} is superseded by {current_generation}")]
    Superseded {
        pinned_generation: u64,
        current_generation: u64,
    },
    #[error("the pinned record differs from the current record of generation {generation}")]
    RecordDiffersFromCurrent { generation: u64 },
    #[error("the record expired at {not_after_unix_ms} (now {now_unix_ms})")]
    Expired {
        not_after_unix_ms: u64,
        now_unix_ms: u64,
    },
}

/// Why a feed event was not applied. Each leaves the affected machine (or,
/// on a gap or an unreadable machine, every machine) syncing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FeedApplyRefusal {
    #[error("lease renewal must extend the current identity")]
    LeaseRenewalMismatch,
    #[error("a delta arrived before any snapshot")]
    FeedNotReady,
    #[error("expected cursor {expected}, received {received}")]
    CursorGap { expected: u64, received: u64 },
    #[error("a snapshot at cursor {received} is older than the feed's {current}")]
    StaleSnapshot { current: u64, received: u64 },
    #[error("generation {received} does not exceed the current {current}")]
    GenerationNotGreater { current: u64, received: u64 },
    #[error("malformed record: {0}")]
    MalformedRecord(MalformedPeerIdentity),
    #[error("machine {machine_id} is syncing until the next snapshot")]
    MachineSyncing { machine_id: MachineId },
}

/// One machine's place in the feed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MachineFeedState {
    Ready(PeerIdentity),
    /// Not to be dialled until a fresh snapshot; the last record known is
    /// kept for diagnosis only, never dialled.
    Syncing {
        last_known: Option<PeerIdentity>,
    },
}

/// The directory as the gateway holds it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PeerDirectoryState {
    /// `None` until the first snapshot.
    cursor: Option<u64>,
    machines: BTreeMap<MachineId, MachineFeedState>,
    applied_events: u64,
}

impl PeerDirectoryState {
    /// A directory that has seen no snapshot: nothing may be dialled.
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cursor(&self) -> Option<u64> {
        self.cursor
    }

    /// Feed events applied, snapshots and deltas alike.
    pub fn applied_events(&self) -> u64 {
        self.applied_events
    }

    pub fn machine(&self, machine_id: MachineId) -> Option<&MachineFeedState> {
        self.machines.get(&machine_id)
    }

    /// Applies one feed event, or refuses it and marks what it touched as
    /// syncing.
    pub fn apply(&mut self, event: DirectoryFeedEvent) -> Result<(), FeedApplyRefusal> {
        match event {
            DirectoryFeedEvent::PeerWithdrawn { cursor, machine_id } => {
                self.check_cursor(cursor)?;
                self.machines.remove(&machine_id);
                self.cursor = Some(cursor);
                self.applied_events += 1;
                Ok(())
            }
            DirectoryFeedEvent::PeerLeaseRenewed {
                cursor,
                machine_id,
                generation,
                identity_key_id,
                not_after_unix_ms,
            } => {
                self.check_cursor(cursor)?;
                match self.machines.get_mut(&machine_id) {
                    Some(MachineFeedState::Ready(peer))
                        if peer.generation == generation
                            && peer.identity_key_id == identity_key_id
                            && peer.not_after_unix_ms < not_after_unix_ms =>
                    {
                        peer.not_after_unix_ms = not_after_unix_ms;
                        self.cursor = Some(cursor);
                        self.applied_events += 1;
                        Ok(())
                    }
                    _ => {
                        let last = self.ready_record(machine_id).ok().cloned();
                        self.machine_syncing(machine_id, last);
                        Err(FeedApplyRefusal::LeaseRenewalMismatch)
                    }
                }
            }
            DirectoryFeedEvent::Snapshot { cursor, records } => self.snapshot(cursor, records),
            DirectoryFeedEvent::PeerIdentityChanged { cursor, record } => {
                self.delta(cursor, record)
            }
        }
    }

    fn snapshot(
        &mut self,
        cursor: u64,
        records: Vec<PeerIdentityRecord>,
    ) -> Result<(), FeedApplyRefusal> {
        if let Some(current) = self.cursor
            && cursor < current
        {
            return Err(FeedApplyRefusal::StaleSnapshot {
                current,
                received: cursor,
            });
        }
        let mut machines = BTreeMap::new();
        let mut first_refusal = None;
        for record in records {
            let Ok(machine_id) = MachineId::from_bytes(*record.machine_id.as_bytes()) else {
                // A row naming no machine cannot be attributed: nothing in
                // this snapshot is trusted.
                self.all_syncing();
                return Err(FeedApplyRefusal::MalformedRecord(
                    MalformedPeerIdentity::MachineId,
                ));
            };
            let state = match PeerIdentity::try_from(record) {
                Ok(identity) if !machines.contains_key(&machine_id) => {
                    MachineFeedState::Ready(identity)
                }
                Ok(_) => MachineFeedState::Syncing { last_known: None },
                Err(malformed) => {
                    first_refusal.get_or_insert(FeedApplyRefusal::MalformedRecord(malformed));
                    MachineFeedState::Syncing { last_known: None }
                }
            };
            machines.insert(machine_id, state);
        }
        self.machines = machines;
        self.cursor = Some(cursor);
        self.applied_events += 1;
        first_refusal.map_or(Ok(()), Err)
    }

    fn check_cursor(&mut self, cursor: u64) -> Result<(), FeedApplyRefusal> {
        let Some(current_cursor) = self.cursor else {
            return Err(FeedApplyRefusal::FeedNotReady);
        };
        let expected = current_cursor.saturating_add(1);
        if cursor != expected || cursor == current_cursor {
            // Rows were lost, and any machine's could be among them.
            self.all_syncing();
            return Err(FeedApplyRefusal::CursorGap {
                expected,
                received: cursor,
            });
        }
        Ok(())
    }
    fn delta(&mut self, cursor: u64, record: PeerIdentityRecord) -> Result<(), FeedApplyRefusal> {
        self.check_cursor(cursor)?;
        let Ok(machine_id) = MachineId::from_bytes(*record.machine_id.as_bytes()) else {
            self.all_syncing();
            return Err(FeedApplyRefusal::MalformedRecord(
                MalformedPeerIdentity::MachineId,
            ));
        };
        let current = match self.machines.get(&machine_id) {
            Some(MachineFeedState::Syncing { .. }) => {
                return Err(FeedApplyRefusal::MachineSyncing { machine_id });
            }
            Some(MachineFeedState::Ready(current)) => Some(current.clone()),
            None => None,
        };
        let identity = match PeerIdentity::try_from(record) {
            Ok(identity) => identity,
            Err(malformed) => {
                self.machine_syncing(machine_id, current);
                return Err(FeedApplyRefusal::MalformedRecord(malformed));
            }
        };
        if let Some(current) = current
            && identity.generation <= current.generation
        {
            let refusal = FeedApplyRefusal::GenerationNotGreater {
                current: current.generation,
                received: identity.generation,
            };
            self.machine_syncing(machine_id, Some(current));
            return Err(refusal);
        }
        self.machines
            .insert(machine_id, MachineFeedState::Ready(identity));
        self.cursor = Some(cursor);
        self.applied_events += 1;
        Ok(())
    }

    fn machine_syncing(&mut self, machine_id: MachineId, last_known: Option<PeerIdentity>) {
        self.machines
            .insert(machine_id, MachineFeedState::Syncing { last_known });
    }

    fn all_syncing(&mut self) {
        for state in self.machines.values_mut() {
            if let MachineFeedState::Ready(identity) = state {
                *state = MachineFeedState::Syncing {
                    last_known: Some(identity.clone()),
                };
            }
        }
    }

    /// The machine's current record, the only one the gateway may dial: the
    /// feed is ready, the machine is ready, and `now < not_after`.
    pub fn dial_target(
        &self,
        machine_id: MachineId,
        now_unix_ms: u64,
    ) -> Result<PeerIdentity, PeerIdentityNotCurrent> {
        let current = self.ready_record(machine_id)?;
        not_expired(current, now_unix_ms)?;
        Ok(current.clone())
    }

    /// The pin is still the machine's current record, whole and unexpired.
    pub fn check_current(
        &self,
        pin: &PeerIdentity,
        now_unix_ms: u64,
    ) -> Result<(), PeerIdentityNotCurrent> {
        let current = self.ready_record(pin.machine_id)?;
        if current.generation != pin.generation {
            return Err(PeerIdentityNotCurrent::Superseded {
                pinned_generation: pin.generation,
                current_generation: current.generation,
            });
        }
        if current.algorithm != pin.algorithm
            || current.machine_id != pin.machine_id
            || current.organization_id != pin.organization_id
            || current.identity_key_id != pin.identity_key_id
            || current.public_key != pin.public_key
            || current.address != pin.address
            || current.not_after_unix_ms < pin.not_after_unix_ms
        {
            return Err(PeerIdentityNotCurrent::RecordDiffersFromCurrent {
                generation: pin.generation,
            });
        }
        not_expired(current, now_unix_ms)
    }

    fn ready_record(&self, machine_id: MachineId) -> Result<&PeerIdentity, PeerIdentityNotCurrent> {
        if self.cursor.is_none() {
            return Err(PeerIdentityNotCurrent::FeedNotReady);
        }
        match self.machines.get(&machine_id) {
            Some(MachineFeedState::Ready(current)) => Ok(current),
            Some(MachineFeedState::Syncing { .. }) => {
                Err(PeerIdentityNotCurrent::MachineSyncing { machine_id })
            }
            None => Err(PeerIdentityNotCurrent::UnknownMachine { machine_id }),
        }
    }
}

fn not_expired(identity: &PeerIdentity, now_unix_ms: u64) -> Result<(), PeerIdentityNotCurrent> {
    if now_unix_ms < identity.not_after_unix_ms {
        Ok(())
    } else {
        Err(PeerIdentityNotCurrent::Expired {
            not_after_unix_ms: identity.not_after_unix_ms,
            now_unix_ms,
        })
    }
}

#[cfg(test)]
#[path = "peer_directory_test.rs"]
mod peer_directory_test;
