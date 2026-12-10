//! What the daemon checks a gateway's workspace ticket and reads against
//! (R40, R2; pq-cryptography R4, R5): Central's ticket signing keys, the
//! authority feed's fences, the machine and organization this daemon serves,
//! and the one injected clock. Shared by every connection; any change wakes
//! them all at once, so a read the change cuts releases nothing more.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use agentstudio_link_core::{
    AuthorityFenceState, ConnectionGrant, check_installable, install_or_refresh,
};
use agentstudio_link_wire::{TicketRefusalReason, WorkspaceTicketBytes};
use tokio::sync::watch;
use workspace_capability_ticket::{
    AuthorityContext, MachineId, OrganizationId, ValidatedTicketKeySet,
};

use crate::link_clock::LinkClock;
use crate::ml_dsa_identity::verify_ml_dsa_65_ticket;

struct AuthorityState {
    key_set: ValidatedTicketKeySet,
    fence: AuthorityFenceState,
}

/// The daemon's ticket authority, shared by every connection it serves.
#[derive(Clone)]
pub struct DaemonAuthority {
    state: Arc<Mutex<AuthorityState>>,
    changes: Arc<watch::Sender<u64>>,
    clock: Arc<dyn LinkClock>,
    machine_id: MachineId,
    organization_id: OrganizationId,
}

impl DaemonAuthority {
    pub fn new(
        clock: Arc<dyn LinkClock>,
        machine_id: MachineId,
        organization_id: OrganizationId,
        key_set: ValidatedTicketKeySet,
        fence: AuthorityFenceState,
    ) -> Self {
        Self {
            state: Arc::new(Mutex::new(AuthorityState { key_set, fence })),
            changes: Arc::new(watch::channel(0).0),
            clock,
            machine_id,
            organization_id,
        }
    }

    fn state(&self) -> MutexGuard<'_, AuthorityState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Applies a change from the authority feed (a floor advanced, a key
    /// removed, the feed lost or restarted, this daemon's identity
    /// replaced) and wakes every connection to recheck its reads.
    pub fn update_fence(&self, change: impl FnOnce(&mut AuthorityFenceState)) {
        change(&mut self.state().fence);
        self.changes.send_modify(|count| *count += 1);
    }

    /// Applies one change from Central's authority feed to the key set and the fences
    /// together, under the one lock, then wakes every connection: no ticket is ever checked
    /// against the keys of one feed state and the fences of another.
    pub fn update_authority(
        &self,
        change: impl FnOnce(&mut ValidatedTicketKeySet, &mut AuthorityFenceState),
    ) {
        {
            let mut state = self.state();
            let AuthorityState { key_set, fence } = &mut *state;
            change(key_set, fence);
        }
        self.changes.send_modify(|count| *count += 1);
    }

    /// Installs a new validated key set and wakes every connection.
    pub fn replace_key_set(&self, key_set: ValidatedTicketKeySet) {
        self.state().key_set = key_set;
        self.changes.send_modify(|count| *count += 1);
    }

    /// Rings every connection's wake without a change: the clock moved.
    pub fn notify(&self) {
        self.changes.send_modify(|count| *count += 1);
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    pub fn fence(&self) -> AuthorityFenceState {
        self.state().fence.clone()
    }

    pub fn key_set(&self) -> ValidatedTicketKeySet {
        self.state().key_set.clone()
    }

    /// Runs `release` against the current fences and time with the authority
    /// held, so no change commits while it runs: a write `release` makes
    /// either saw a change that committed before it, or precedes one that
    /// commits after (R40, R2).
    pub(crate) fn while_held<T>(&self, release: impl FnOnce(&AuthorityFenceState, u64) -> T) -> T {
        let state = self.state();
        release(&state.fence, self.now_unix_ms())
    }

    pub fn clock(&self) -> &Arc<dyn LinkClock> {
        &self.clock
    }

    pub fn now_unix_ms(&self) -> u64 {
        self.clock.now_unix_ms()
    }

    /// Verifies a presented ticket for a connection served under
    /// `serving_generation`, and returns the grant it installs in place of
    /// `current`. The daemon's own identity is checked first, the feed next,
    /// then Central's decoding, binding and signature, then the fences.
    pub(crate) fn grant_for(
        &self,
        ticket: &WorkspaceTicketBytes,
        serving_generation: u64,
        current: Option<&ConnectionGrant>,
        grant_generation: u64,
    ) -> Result<ConnectionGrant, TicketRefusalReason> {
        let now = self.now_unix_ms();
        let state = self.state();
        if state.fence.daemon_identity_generation != serving_generation {
            return Err(TicketRefusalReason::IdentityNotCurrent);
        }
        let feed_epoch = state
            .fence
            .feed_epoch
            .ok_or(TicketRefusalReason::AuthorityUnavailable)?;
        // The daemon serves every member the Router machine feed carries
        // person floors for (`AuthorityContext::for_router`).
        let authority = AuthorityContext::for_router(
            self.organization_id,
            self.machine_id,
            &state.fence.person_revisions,
            &state.key_set,
        );
        let verified = verify_ml_dsa_65_ticket(ticket.as_bytes(), &authority, now)?;
        let grant =
            ConnectionGrant::capture(&verified, feed_epoch, serving_generation, grant_generation);
        check_installable(&grant, &state.fence, now)?;
        install_or_refresh(current, grant)
    }
}

#[cfg(test)]
#[path = "daemon_authority_test.rs"]
mod daemon_authority_test;
