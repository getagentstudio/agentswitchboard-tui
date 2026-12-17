//! One sync session of Central's ticket authority feed as the daemon reads it
//! (`sessions/DEL-23`, R58, R40). Pure: it takes the session's frames in order and says what
//! the daemon's authority must become; `install_into` and `fail_closed` apply that to the
//! daemon's `DaemonAuthority`.
//!
//! The session runs: snapshot chunks, numbered catch-up pushes, `RevocationSyncReady`, then
//! numbered live pushes. Nothing is admitted until the snapshot and its catch-up are whole
//! (`Ready`); from then on each push is applied at once. Anything out of order, from another
//! session, past a cap, or not a valid key or id ends the session: the daemon fails closed
//! (no feed epoch, so nothing is admitted and every admitted read is cut) until a new session
//! is whole. The feed epoch is the session's own id, so a grant captured under one session
//! releases nothing under the next.

use agentstudio_link_core::{AuthorityFeedEpoch, AuthorityFenceState};
use agentstudio_link_quiche::DaemonAuthority;
use central_link_protocol::ticket_authority_feed::{
    MAX_AUTHORITY_FLOORS_PER_CHUNK, MAX_PUBLISHED_TICKET_KEYS, RevocationPush, RevocationSyncChunk,
    RevocationSyncReady, TicketAuthorityFeedFrame, TicketAuthorityRefusal,
};
use uuid::Uuid;
use workspace_capability_ticket::ValidatedTicketKeySet;
use workspace_ids::TicketAuthoritySyncId;

use crate::authority_floor_ledger::{AuthorityLedger, LedgerRefusal};

/// Most snapshot chunks one session may send: 2,097,152 floors at the per-chunk cap.
pub const MAX_SNAPSHOT_CHUNKS: u32 = 4_096;

/// Why a sync session ended with the daemon fenced. None carries key bytes.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FeedViolation {
    #[error("Central refused the sync session ({0})")]
    Refused(&'static str),
    #[error("a frame names another sync session")]
    SyncIdMismatch,
    #[error("snapshot chunk {got} arrived where chunk {expected} was due")]
    ChunkOutOfOrder { expected: u32, got: u32 },
    #[error("a snapshot chunk names another snapshot sequence")]
    SnapshotSeqChanged,
    #[error("a snapshot chunk arrived after the last one")]
    ChunkAfterLast,
    #[error("ticket keys arrived outside the first snapshot chunk")]
    KeysOutsideFirstChunk,
    #[error("a snapshot chunk is over its cap")]
    ChunkOverCap,
    #[error("the snapshot is over {MAX_SNAPSHOT_CHUNKS} chunks")]
    TooManyChunks,
    #[error("push {got} arrived where push {expected} was due")]
    StreamSeqGap { expected: u64, got: u64 },
    #[error("a push arrived before the snapshot was whole")]
    PushBeforeSnapshot,
    #[error("ready arrived before the snapshot was whole")]
    ReadyBeforeSnapshot,
    #[error("ready names push {named} but push {received} was the last received")]
    ReadyCountMismatch { named: u64, received: u64 },
    #[error("ready arrived twice")]
    ReadyTwice,
    #[error("the sync id is not a UUIDv7 feed epoch")]
    SyncIdNotEpoch,
    #[error("{0}")]
    Ledger(#[from] LedgerRefusal),
}

/// The key set and fences the daemon now holds. The fences' identity generation is the
/// daemon's, kept as it was when installed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishedAuthority {
    pub key_set: ValidatedTicketKeySet,
    pub fence: AuthorityFenceState,
}

impl PublishedAuthority {
    /// Installs the keys and fences in one change and wakes every connection.
    pub fn install_into(self, authority: &DaemonAuthority) {
        let Self {
            key_set: published_keys,
            fence: published_fence,
        } = self;
        authority.update_authority(move |key_set, fence| {
            let identity = fence.daemon_identity_generation;
            *key_set = published_keys;
            *fence = published_fence;
            fence.daemon_identity_generation = identity;
        });
    }
}

/// Fences the daemon: no feed epoch, so nothing is admitted and every admitted read is cut.
pub fn fail_closed(authority: &DaemonAuthority) {
    authority.update_authority(|_, fence| fence.feed_epoch = None);
}

/// What one frame changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FeedOutcome {
    /// The snapshot is still arriving; the daemon stays as it is.
    Pending,
    /// The daemon's authority is now this. `became_ready` marks the session's first.
    Publish {
        authority: PublishedAuthority,
        became_ready: bool,
    },
    /// The session is over; the daemon must fail closed.
    FailClosed(FeedViolation),
}

#[derive(Clone, Debug)]
enum FeedPhase {
    Snapshot {
        snapshot_seq: Option<u64>,
        next_chunk: u32,
        last_chunk_seen: bool,
        ledger: AuthorityLedger,
        last_stream_seq: u64,
    },
    Ready {
        ledger: AuthorityLedger,
        last_stream_seq: u64,
    },
    Closed,
}

/// One sync session, from `SubscribeTicketAuthority` to its end.
#[derive(Clone, Debug)]
pub struct CentralAuthorityFeed {
    sync_id: TicketAuthoritySyncId,
    epoch: Option<AuthorityFeedEpoch>,
    phase: FeedPhase,
}

impl CentralAuthorityFeed {
    /// The session the daemon just opened with `sync_id`.
    pub fn subscribed(sync_id: TicketAuthoritySyncId) -> Self {
        let epoch = Uuid::parse_str(sync_id.as_str())
            .ok()
            .and_then(AuthorityFeedEpoch::new);
        Self {
            sync_id,
            epoch,
            phase: FeedPhase::Snapshot {
                snapshot_seq: None,
                next_chunk: 0,
                last_chunk_seen: false,
                ledger: AuthorityLedger::default(),
                last_stream_seq: 0,
            },
        }
    }

    pub fn sync_id(&self) -> &TicketAuthoritySyncId {
        &self.sync_id
    }

    pub fn is_ready(&self) -> bool {
        matches!(self.phase, FeedPhase::Ready { .. })
    }

    /// Takes the session's next frame.
    pub fn apply(&mut self, frame: TicketAuthorityFeedFrame) -> FeedOutcome {
        if matches!(self.phase, FeedPhase::Closed) {
            return FeedOutcome::Pending;
        }
        match self.step(frame) {
            Ok(outcome) => outcome,
            Err(violation) => {
                self.phase = FeedPhase::Closed;
                FeedOutcome::FailClosed(violation)
            }
        }
    }

    fn step(&mut self, frame: TicketAuthorityFeedFrame) -> Result<FeedOutcome, FeedViolation> {
        if frame.sync_id() != &self.sync_id {
            return Err(FeedViolation::SyncIdMismatch);
        }
        let epoch = self.epoch.ok_or(FeedViolation::SyncIdNotEpoch)?;
        match frame {
            TicketAuthorityFeedFrame::Refused(refused) => {
                Err(FeedViolation::Refused(match refused.reason {
                    TicketAuthorityRefusal::NotPermitted {} => "not-permitted",
                    TicketAuthorityRefusal::Unavailable {} => "unavailable",
                }))
            }
            TicketAuthorityFeedFrame::SyncChunk(chunk) => {
                self.take_chunk(&chunk)?;
                Ok(FeedOutcome::Pending)
            }
            TicketAuthorityFeedFrame::Push(push) => self.take_push(&push, epoch),
            TicketAuthorityFeedFrame::Ready(ready) => self.take_ready(&ready, epoch),
        }
    }

    fn take_chunk(&mut self, chunk: &RevocationSyncChunk) -> Result<(), FeedViolation> {
        let FeedPhase::Snapshot {
            snapshot_seq,
            next_chunk,
            last_chunk_seen,
            ledger,
            ..
        } = &mut self.phase
        else {
            return Err(FeedViolation::ChunkAfterLast);
        };
        if *last_chunk_seen {
            return Err(FeedViolation::ChunkAfterLast);
        }
        if chunk.chunk_index != *next_chunk {
            return Err(FeedViolation::ChunkOutOfOrder {
                expected: *next_chunk,
                got: chunk.chunk_index,
            });
        }
        if *next_chunk >= MAX_SNAPSHOT_CHUNKS {
            return Err(FeedViolation::TooManyChunks);
        }
        match snapshot_seq {
            None => {
                *snapshot_seq = Some(chunk.snapshot_seq);
                *ledger = AuthorityLedger::at_snapshot(chunk.snapshot_seq);
            }
            Some(seq) if *seq == chunk.snapshot_seq => {}
            Some(_) => return Err(FeedViolation::SnapshotSeqChanged),
        }
        if chunk.chunk_index != 0 && !chunk.ticket_keys.is_empty() {
            return Err(FeedViolation::KeysOutsideFirstChunk);
        }
        if chunk.ticket_keys.len() > MAX_PUBLISHED_TICKET_KEYS
            || chunk.floors.len() > MAX_AUTHORITY_FLOORS_PER_CHUNK
        {
            return Err(FeedViolation::ChunkOverCap);
        }
        for key in &chunk.ticket_keys {
            ledger.publish_key(key)?;
        }
        for floor in &chunk.floors {
            ledger.apply_floor(floor)?;
        }
        *next_chunk += 1;
        *last_chunk_seen = chunk.is_last_chunk;
        Ok(())
    }

    fn take_push(
        &mut self,
        push: &RevocationPush,
        epoch: AuthorityFeedEpoch,
    ) -> Result<FeedOutcome, FeedViolation> {
        let (ledger, last_stream_seq, ready) = match &mut self.phase {
            FeedPhase::Snapshot {
                last_chunk_seen: false,
                ..
            } => return Err(FeedViolation::PushBeforeSnapshot),
            FeedPhase::Snapshot {
                ledger,
                last_stream_seq,
                ..
            } => (ledger, last_stream_seq, false),
            FeedPhase::Ready {
                ledger,
                last_stream_seq,
            } => (ledger, last_stream_seq, true),
            FeedPhase::Closed => return Ok(FeedOutcome::Pending),
        };
        let expected = last_stream_seq.saturating_add(1);
        if push.stream_seq != expected {
            return Err(FeedViolation::StreamSeqGap {
                expected,
                got: push.stream_seq,
            });
        }
        ledger.apply_delta(&push.delta)?;
        *last_stream_seq = push.stream_seq;
        if !ready {
            // Catch-up: held until Ready says the snapshot and its changes are whole.
            return Ok(FeedOutcome::Pending);
        }
        let (key_set, fence) = ledger.project(epoch)?;
        Ok(FeedOutcome::Publish {
            authority: PublishedAuthority { key_set, fence },
            became_ready: false,
        })
    }

    fn take_ready(
        &mut self,
        ready: &RevocationSyncReady,
        epoch: AuthorityFeedEpoch,
    ) -> Result<FeedOutcome, FeedViolation> {
        let phase = std::mem::replace(&mut self.phase, FeedPhase::Closed);
        let FeedPhase::Snapshot {
            last_chunk_seen,
            ledger,
            last_stream_seq,
            ..
        } = phase
        else {
            return Err(FeedViolation::ReadyTwice);
        };
        if !last_chunk_seen {
            return Err(FeedViolation::ReadyBeforeSnapshot);
        }
        if ready.last_stream_seq != last_stream_seq {
            return Err(FeedViolation::ReadyCountMismatch {
                named: ready.last_stream_seq,
                received: last_stream_seq,
            });
        }
        let (key_set, fence) = ledger.project(epoch)?;
        self.phase = FeedPhase::Ready {
            ledger,
            last_stream_seq,
        };
        Ok(FeedOutcome::Publish {
            authority: PublishedAuthority { key_set, fence },
            became_ready: true,
        })
    }
}

#[cfg(test)]
#[path = "central_authority_feed_test.rs"]
pub(crate) mod tests;
