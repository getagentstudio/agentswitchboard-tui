//! The directory feed against a model written from the rule (R40;
//! pq-cryptography R5): random runs of snapshots, ordered and gapped deltas,
//! malformed rows, generations that do and do not grow, and a moving UTC
//! clock. After every step the gateway may dial a machine only when the
//! model says its current record is ready and unexpired, and every pin taken
//! earlier stays current only while it is still that record.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{Ipv4Addr, SocketAddr};

use hegel::TestCase;
use hegel::generators::{self as gs, Generator as _};

use super::*;
use agentstudio_test_support::{ReachTracker, campaign_settings};

/// A UUIDv7 whose bytes all derive from `tag`.
fn v7(tag: u8) -> Uuid {
    let mut bytes = [tag; 16];
    bytes[6] = 0x70 | (tag & 0x0f);
    bytes[8] = 0x80 | (tag & 0x3f);
    Uuid::from_bytes(bytes)
}

const MACHINES: u8 = 3;

fn machine_uuid(index: u8) -> Uuid {
    v7(0x10 + index)
}

fn machine_id(index: u8) -> MachineId {
    MachineId::from_bytes(*machine_uuid(index).as_bytes()).unwrap()
}

fn record(machine: u8, generation: u64, not_after_unix_ms: u64) -> PeerIdentityRecord {
    let key_byte = machine
        .wrapping_mul(31)
        .wrapping_add(u8::try_from(generation % 251).unwrap());
    PeerIdentityRecord {
        algorithm: PeerIdentityAlgorithm::MlDsa65,
        public_key: vec![key_byte; ML_DSA_65_PUBLIC_KEY_BYTES],
        identity_key_id: v7(0x40 + key_byte % 16),
        generation,
        machine_id: machine_uuid(machine),
        organization_id: v7(0x30),
        address: SocketAddr::from((Ipv4Addr::LOCALHOST, 40_000 + u16::from(machine))),
        not_after_unix_ms,
    }
}

fn malformed(mut row: PeerIdentityRecord) -> PeerIdentityRecord {
    row.public_key.pop();
    row
}

/// The rule, restated as sets: which machines are dialable now.
#[derive(Default)]
struct Model {
    cursor: Option<u64>,
    ready: BTreeMap<MachineId, PeerIdentity>,
    syncing: BTreeSet<MachineId>,
}

impl Model {
    fn mark_syncing(&mut self, machine: MachineId) {
        self.ready.remove(&machine);
        self.syncing.insert(machine);
    }

    fn expected_dial(&self, machine: MachineId, now: u64) -> Option<PeerIdentity> {
        self.cursor?;
        let current = self.ready.get(&machine)?;
        (now < current.not_after_unix_ms()).then(|| current.clone())
    }

    fn expected_check(&self, pin: &PeerIdentity, now: u64) -> Result<(), PeerIdentityNotCurrent> {
        let machine_id = pin.machine_id();
        if self.cursor.is_none() {
            return Err(PeerIdentityNotCurrent::FeedNotReady);
        }
        if self.syncing.contains(&machine_id) {
            return Err(PeerIdentityNotCurrent::MachineSyncing { machine_id });
        }
        let Some(current) = self.ready.get(&machine_id) else {
            return Err(PeerIdentityNotCurrent::UnknownMachine { machine_id });
        };
        if current.generation() != pin.generation() {
            return Err(PeerIdentityNotCurrent::Superseded {
                pinned_generation: pin.generation(),
                current_generation: current.generation(),
            });
        }
        let mut extended = pin.clone();
        extended.not_after_unix_ms = extended.not_after_unix_ms.max(current.not_after_unix_ms());
        if *current != extended {
            return Err(PeerIdentityNotCurrent::RecordDiffersFromCurrent {
                generation: pin.generation(),
            });
        }
        if now >= current.not_after_unix_ms() {
            return Err(PeerIdentityNotCurrent::Expired {
                not_after_unix_ms: current.not_after_unix_ms(),
                now_unix_ms: now,
            });
        }
        Ok(())
    }
}

const DIRECTORY_REACH: &[&str] = &[
    "a delta before any snapshot refused",
    "a snapshot made machines dialable",
    "an ordered delta installed a newer generation",
    "a delta for a new machine made it dialable",
    "a generation that does not grow made the machine syncing",
    "a malformed delta made the machine syncing",
    "a malformed snapshot row made the machine syncing",
    "a duplicate snapshot row made the machine syncing",
    "a cursor gap made every machine syncing",
    "an ordered delta refused while the machine is syncing",
    "a fresh snapshot cleared syncing",
    "a stale snapshot refused",
    "a dial refused at exactly not_after",
    "a dial refused after not_after",
    "a superseded pin refused",
    "a pin current after other machines changed",
];

/// Snapshots, deltas and clock moves over three machines: the directory
/// dials and checks exactly as the rule says, after every step.
#[test]
fn the_directory_dials_only_a_ready_current_unexpired_record() {
    let mut reach = ReachTracker::new(DIRECTORY_REACH);
    hegel::Hegel::new(|tc| directory_follows_the_rule(&tc, &mut reach))
        .settings(campaign_settings("peer directory feed", 800))
        .run();
    reach.assert_all_reached();
}

/// What a step's reach label claims the directory shows afterwards.
enum Shown {
    /// The verdict alone: the state is the model's, checked for every
    /// machine.
    Verdict,
    /// No machine is dialled before the first snapshot.
    FeedNotReady,
    /// Each machine named is refused as syncing.
    Syncing(Vec<MachineId>),
    /// Some machine is dialled.
    SomeDialable,
    /// No machine is syncing, and some machine is dialled.
    NoneSyncingSomeDialable,
    /// The machine is dialled at exactly this generation.
    Dialable(MachineId, u64),
}

/// A label and what it claims; marked only once the directory shows it.
type Claim = (&'static str, Shown);

impl Shown {
    /// Asserts the claims the step's own refusal made certain; for the
    /// claims an expiry can still void, says whether the directory shows them.
    fn confirmed(&self, directory: &PeerDirectoryState, now: u64) -> bool {
        let dial = |machine_id| directory.dial_target(machine_id, now);
        let machines = || (0..MACHINES).map(machine_id);
        match self {
            Self::Verdict => true,
            Self::FeedNotReady => {
                for id in machines() {
                    assert_eq!(dial(id), Err(PeerIdentityNotCurrent::FeedNotReady));
                }
                true
            }
            Self::Syncing(ids) => {
                for id in ids {
                    assert_eq!(
                        dial(*id),
                        Err(PeerIdentityNotCurrent::MachineSyncing { machine_id: *id })
                    );
                }
                true
            }
            Self::SomeDialable => machines().any(|id| dial(id).is_ok()),
            Self::NoneSyncingSomeDialable => {
                let syncing =
                    |id| matches!(dial(id), Err(PeerIdentityNotCurrent::MachineSyncing { .. }));
                !machines().any(syncing) && machines().any(|id| dial(id).is_ok())
            }
            Self::Dialable(id, generation) => {
                dial(*id).is_ok_and(|identity| identity.generation() == *generation)
            }
        }
    }
}

fn directory_follows_the_rule(tc: &TestCase, reach: &mut ReachTracker) {
    let mut directory = PeerDirectoryState::new();
    let mut model = Model::default();
    let mut now: u64 = 1_000;
    let mut pins: Vec<PeerIdentity> = Vec::new();
    let steps = tc.draw(gs::integers::<usize>().min_value(1).max_value(24));
    for _ in 0..steps {
        let claims = match tc.draw(gs::integers::<u8>().max_value(5)) {
            0 => snapshot_step(tc, &mut directory, &mut model, now),
            1..=3 => delta_step(tc, &mut directory, &mut model, now),
            _ => {
                now += tc.draw(gs::integers::<u64>().max_value(400));
                Vec::new()
            }
        };
        check_every_machine(&directory, &model, now, &mut pins, reach);
        // Each step's labels count only after the state check above and the
        // directory showing what the label names.
        for (label, shown) in claims {
            if shown.confirmed(&directory, now) {
                reach.mark(label);
            }
        }
    }
}

fn not_after(tc: &TestCase, now: u64) -> u64 {
    now + tc.draw(gs::integers::<u64>().max_value(600))
}

fn snapshot_step(
    tc: &TestCase,
    directory: &mut PeerDirectoryState,
    model: &mut Model,
    now: u64,
) -> Vec<Claim> {
    let base = model.cursor.unwrap_or(0);
    let cursor = if model.cursor.is_some() && tc.draw(gs::integers::<u8>().max_value(5)) == 0 {
        base.saturating_sub(1 + tc.draw(gs::integers::<u64>().max_value(2)))
    } else {
        base + tc.draw(gs::integers::<u64>().max_value(3))
    };
    let rows: Vec<(u8, u64, bool)> = tc.draw(gs::vecs(gs::tuples3(
        gs::integers::<u8>().max_value(MACHINES - 1),
        gs::integers::<u64>().max_value(6),
        gs::integers::<u8>().max_value(7).map(|draw| draw == 0),
    )));
    let records: Vec<PeerIdentityRecord> = rows
        .iter()
        .map(|(machine, generation, broken)| {
            let row = record(*machine, *generation, not_after(tc, now));
            if *broken { malformed(row) } else { row }
        })
        .collect();
    let was_syncing = !model.syncing.is_empty();
    let verdict = directory.apply(DirectoryFeedEvent::Snapshot {
        cursor,
        records: records.clone(),
    });
    if let Some(current) = model.cursor
        && cursor < current
    {
        assert_eq!(
            verdict,
            Err(FeedApplyRefusal::StaleSnapshot {
                current,
                received: cursor
            })
        );
        return vec![("a stale snapshot refused", Shown::Verdict)];
    }
    let mut claims = Vec::new();
    let mut ready = BTreeMap::new();
    let mut syncing = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let mut first_malformed = None;
    for (row, (machine, _, broken)) in records.into_iter().zip(&rows) {
        let id = machine_id(*machine);
        // A malformed row is reported as malformed wherever it stands; a
        // second row for a machine makes it syncing either way.
        let duplicate = !seen.insert(id);
        if *broken {
            ready.remove(&id);
            syncing.insert(id);
            first_malformed.get_or_insert(FeedApplyRefusal::MalformedRecord(
                MalformedPeerIdentity::PublicKeyLength {
                    len: ML_DSA_65_PUBLIC_KEY_BYTES - 1,
                },
            ));
            claims.push((
                "a malformed snapshot row made the machine syncing",
                Shown::Syncing(vec![id]),
            ));
        } else if duplicate {
            ready.remove(&id);
            syncing.insert(id);
            claims.push((
                "a duplicate snapshot row made the machine syncing",
                Shown::Syncing(vec![id]),
            ));
        } else {
            ready.insert(id, PeerIdentity::try_from(row).unwrap());
        }
    }
    assert_eq!(verdict, first_malformed.map_or(Ok(()), Err));
    claims.push(("a snapshot made machines dialable", Shown::SomeDialable));
    if was_syncing && syncing.is_empty() {
        claims.push((
            "a fresh snapshot cleared syncing",
            Shown::NoneSyncingSomeDialable,
        ));
    }
    *model = Model {
        cursor: Some(cursor),
        ready,
        syncing,
    };
    claims
}

fn delta_step(
    tc: &TestCase,
    directory: &mut PeerDirectoryState,
    model: &mut Model,
    now: u64,
) -> Vec<Claim> {
    let machine = tc.draw(gs::integers::<u8>().max_value(MACHINES - 1));
    let id = machine_id(machine);
    let generation = tc.draw(gs::integers::<u64>().max_value(8));
    let gap = tc
        .draw(gs::integers::<u64>().max_value(6))
        .saturating_sub(4);
    let broken = tc.draw(gs::integers::<u8>().max_value(7)) == 0;
    let cursor = model.cursor.unwrap_or(0) + 1 + gap;
    let row = record(machine, generation, not_after(tc, now));
    let row = if broken { malformed(row) } else { row };
    let verdict = directory.apply(DirectoryFeedEvent::PeerIdentityChanged {
        cursor,
        record: row.clone(),
    });
    let Some(current_cursor) = model.cursor else {
        assert_eq!(verdict, Err(FeedApplyRefusal::FeedNotReady));
        return vec![("a delta before any snapshot refused", Shown::FeedNotReady)];
    };
    if gap > 0 {
        assert_eq!(
            verdict,
            Err(FeedApplyRefusal::CursorGap {
                expected: current_cursor + 1,
                received: cursor
            })
        );
        let ready: Vec<MachineId> = model.ready.keys().copied().collect();
        for ready_machine in &ready {
            model.mark_syncing(*ready_machine);
        }
        if ready.is_empty() {
            return Vec::new();
        }
        return vec![(
            "a cursor gap made every machine syncing",
            Shown::Syncing(ready),
        )];
    }
    if model.syncing.contains(&id) {
        assert_eq!(
            verdict,
            Err(FeedApplyRefusal::MachineSyncing { machine_id: id })
        );
        // The latch: the ordered delta left the machine syncing.
        return vec![(
            "an ordered delta refused while the machine is syncing",
            Shown::Syncing(vec![id]),
        )];
    }
    if broken {
        assert!(matches!(verdict, Err(FeedApplyRefusal::MalformedRecord(_))));
        model.mark_syncing(id);
        return vec![(
            "a malformed delta made the machine syncing",
            Shown::Syncing(vec![id]),
        )];
    }
    if let Some(current) = model.ready.get(&id)
        && generation <= current.generation()
    {
        assert_eq!(
            verdict,
            Err(FeedApplyRefusal::GenerationNotGreater {
                current: current.generation(),
                received: generation
            })
        );
        model.mark_syncing(id);
        return vec![(
            "a generation that does not grow made the machine syncing",
            Shown::Syncing(vec![id]),
        )];
    }
    assert_eq!(verdict, Ok(()));
    let label = if model.ready.contains_key(&id) {
        "an ordered delta installed a newer generation"
    } else {
        "a delta for a new machine made it dialable"
    };
    model.ready.insert(id, PeerIdentity::try_from(row).unwrap());
    model.cursor = Some(cursor);
    vec![(label, Shown::Dialable(id, generation))]
}

fn check_every_machine(
    directory: &PeerDirectoryState,
    model: &Model,
    now: u64,
    pins: &mut Vec<PeerIdentity>,
    reach: &mut ReachTracker,
) {
    for machine in 0..MACHINES {
        let id = machine_id(machine);
        let dialled = directory.dial_target(id, now);
        match model.expected_dial(id, now) {
            Some(expected) => {
                assert_eq!(dialled.as_ref(), Ok(&expected));
                if !pins.contains(&expected) {
                    pins.push(expected);
                }
            }
            None => {
                assert!(dialled.is_err(), "dialled {id:?} against the rule");
                if let Some(current) = model.ready.get(&id) {
                    assert_eq!(
                        dialled,
                        Err(PeerIdentityNotCurrent::Expired {
                            not_after_unix_ms: current.not_after_unix_ms(),
                            now_unix_ms: now
                        })
                    );
                    if now == current.not_after_unix_ms() {
                        reach.mark("a dial refused at exactly not_after");
                    } else {
                        reach.mark("a dial refused after not_after");
                    }
                }
            }
        }
    }
    for pin in pins.iter() {
        let expected = model.expected_check(pin, now);
        assert_eq!(directory.check_current(pin, now), expected);
        match expected {
            Err(PeerIdentityNotCurrent::Superseded { .. }) => {
                reach.mark("a superseded pin refused");
            }
            Ok(()) if directory.applied_events() > 1 && pins.len() > 1 => {
                reach.mark("a pin current after other machines changed");
            }
            _ => {}
        }
    }
}

#[test]
fn a_row_naming_no_machine_makes_every_machine_syncing() {
    let mut directory = PeerDirectoryState::new();
    directory
        .apply(DirectoryFeedEvent::Snapshot {
            cursor: 1,
            records: vec![record(0, 1, 5_000)],
        })
        .unwrap();
    let mut unattributable = record(1, 1, 5_000);
    unattributable.machine_id = Uuid::from_bytes([0; 16]);

    let verdict = directory.apply(DirectoryFeedEvent::PeerIdentityChanged {
        cursor: 2,
        record: unattributable,
    });

    assert_eq!(
        verdict,
        Err(FeedApplyRefusal::MalformedRecord(
            MalformedPeerIdentity::MachineId
        ))
    );
    assert_eq!(
        directory.dial_target(machine_id(0), 1_000),
        Err(PeerIdentityNotCurrent::MachineSyncing {
            machine_id: machine_id(0)
        })
    );
}

#[test]
fn renewal_extends_the_original_pin_until_expiry_or_withdrawal() {
    let mut directory = PeerDirectoryState::new();
    directory
        .apply(DirectoryFeedEvent::Snapshot {
            cursor: 1,
            records: vec![record(0, 1, 100)],
        })
        .unwrap();
    let machine_id = machine_id(0);
    let pin = directory.dial_target(machine_id, 10).unwrap();
    let renewal =
        |generation, identity_key_id, not_after_unix_ms| DirectoryFeedEvent::PeerLeaseRenewed {
            cursor: 2,
            machine_id,
            generation,
            identity_key_id,
            not_after_unix_ms,
        };
    for invalid in [
        renewal(2, pin.identity_key_id(), 200),
        renewal(1, v7(0x30), 200),
        renewal(1, pin.identity_key_id(), 100),
    ] {
        let mut copy = directory.clone();
        assert_eq!(
            copy.apply(invalid),
            Err(FeedApplyRefusal::LeaseRenewalMismatch)
        );
        assert!(matches!(
            copy.check_current(&pin, 10),
            Err(PeerIdentityNotCurrent::MachineSyncing { .. })
        ));
    }
    directory
        .apply(renewal(1, pin.identity_key_id(), 200))
        .unwrap();
    assert_eq!(directory.check_current(&pin, 199), Ok(()));
    assert!(matches!(
        directory.check_current(&pin, 200),
        Err(PeerIdentityNotCurrent::Expired { .. })
    ));
    directory
        .apply(DirectoryFeedEvent::PeerWithdrawn {
            cursor: 3,
            machine_id,
        })
        .unwrap();
    assert_eq!(
        directory.check_current(&pin, 150),
        Err(PeerIdentityNotCurrent::UnknownMachine { machine_id })
    );
}
