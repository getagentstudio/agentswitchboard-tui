//! The gateway's live copy of Central's directory feed, shared by every
//! dial and every introduced connection (R40). Each applied event wakes the
//! connections at once, so one whose pin stopped being current is cut
//! before it releases anything more.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use agentstudio_link_core::{
    DirectoryFeedEvent, FeedApplyRefusal, MachineFeedState, PeerDirectoryState, PeerIdentity,
    PeerIdentityNotCurrent,
};
use tokio::sync::watch;
use workspace_capability_ticket::MachineId;

/// One gateway's directory: the feed's state and the wake it rings.
#[derive(Clone)]
pub struct PeerDirectory {
    state: Arc<Mutex<PeerDirectoryState>>,
    changes: Arc<watch::Sender<u64>>,
}

impl Default for PeerDirectory {
    fn default() -> Self {
        Self::new()
    }
}

impl PeerDirectory {
    /// A directory that has seen no snapshot: nothing may be dialled.
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(PeerDirectoryState::new())),
            changes: Arc::new(watch::channel(0).0),
        }
    }

    fn state(&self) -> MutexGuard<'_, PeerDirectoryState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Applies one feed event and wakes every connection, applied or
    /// refused: a refusal can make a machine syncing too.
    pub fn apply(&self, event: DirectoryFeedEvent) -> Result<(), FeedApplyRefusal> {
        let verdict = self.state().apply(event);
        self.changes.send_modify(|count| *count += 1);
        verdict
    }

    /// Losing a broker subscription invalidates every pin, including after a cursor reset.
    pub fn reset_subscription(&self) {
        *self.state() = PeerDirectoryState::new();
        self.notify();
    }

    pub(crate) fn current_expiry(&self, pin: &PeerIdentity) -> u64 {
        match self.state().machine(pin.machine_id()) {
            Some(MachineFeedState::Ready(peer)) if peer.generation() == pin.generation() => {
                peer.not_after_unix_ms()
            }
            _ => pin.not_after_unix_ms(),
        }
    }
    /// Rings every connection's wake: the UTC clock moved past a record's
    /// `not_after`, or anything else the connections must recheck.
    pub fn notify(&self) {
        self.changes.send_modify(|count| *count += 1);
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    pub fn dial_target(
        &self,
        machine_id: MachineId,
        now_unix_ms: u64,
    ) -> Result<PeerIdentity, PeerIdentityNotCurrent> {
        self.state().dial_target(machine_id, now_unix_ms)
    }

    pub fn check_current(
        &self,
        pin: &PeerIdentity,
        now_unix_ms: u64,
    ) -> Result<(), PeerIdentityNotCurrent> {
        self.state().check_current(pin, now_unix_ms)
    }

    pub fn machine(&self, machine_id: MachineId) -> Option<MachineFeedState> {
        self.state().machine(machine_id).cloned()
    }

    pub fn cursor(&self) -> Option<u64> {
        self.state().cursor()
    }

    pub fn applied_events(&self) -> u64 {
        self.state().applied_events()
    }
}
