use super::diagnostic_sink::{DiagnosticSink, GatewayDiagnostic};
use agentstudio_link_core::{
    DirectoryFeedEvent as Event, FeedApplyRefusal, LinkClock, PeerIdentity, PeerIdentityNotCurrent,
    PeerIdentityRecord as Record,
};
use std::{collections::BTreeMap, time::Duration};
use uuid::Uuid;
use workspace_capability_ticket::MachineId;
pub trait PeerDirectoryPort: Send + Sync + 'static {
    fn apply(&self, event: Event) -> Result<(), FeedApplyRefusal>;
    fn reset_subscription(&self);
    fn notify(&self);
    fn dial_target(
        &self,
        machine_id: MachineId,
        now_unix_ms: u64,
    ) -> Result<PeerIdentity, PeerIdentityNotCurrent>;
    fn check_current(
        &self,
        pin: &PeerIdentity,
        now_unix_ms: u64,
    ) -> Result<(), PeerIdentityNotCurrent>;
    fn subscribe(&self) -> tokio::sync::watch::Receiver<u64>;
}
pub trait PeerDirectorySource: Send {
    type Error;
    fn next_event(&mut self) -> futures_util::future::BoxFuture<'_, Result<Event, Self::Error>>;
}
#[derive(Default)]
pub struct PeerFloorGuard {
    floors: BTreeMap<Uuid, Record>,
}
impl PeerFloorGuard {
    pub fn check_floor(&self, row: &Record, delta: bool) -> bool {
        if let Some(last) = self.floors.get(&row.machine_id) {
            if row.generation < last.generation {
                return false;
            }
            if row.generation == last.generation {
                let mut renewed = last.clone();
                renewed.not_after_unix_ms = last.not_after_unix_ms.max(row.not_after_unix_ms);
                if delta || &renewed != row {
                    return false;
                }
            }
        }
        true
    }
    pub fn record_applied(&mut self, event: Event) {
        match event {
            Event::Snapshot { records, .. } => self
                .floors
                .extend(records.into_iter().map(|r| (r.machine_id, r))),
            Event::PeerIdentityChanged { record, .. } => {
                self.floors.insert(record.machine_id, record);
            }
            Event::PeerLeaseRenewed {
                machine_id,
                not_after_unix_ms,
                ..
            } => {
                if let Some(row) = self
                    .floors
                    .get_mut(&Uuid::from_bytes(*machine_id.as_bytes()))
                {
                    row.not_after_unix_ms = not_after_unix_ms;
                }
            }
            Event::PeerWithdrawn { .. } => {}
        }
    }
}
const PEER_DIRECTORY_INITIAL_WAIT: Duration = Duration::from_secs(10);

/// Subscribe before checking the directory so a concurrent first snapshot cannot be lost.
pub async fn wait_for_initial_peer(
    directory: &dyn PeerDirectoryPort,
    machine_id: MachineId,
    clock: &dyn LinkClock,
    diagnostics: &dyn DiagnosticSink,
) -> Result<(), &'static str> {
    let mut changes = directory.subscribe();
    let mut limit = clock.sleep_until(clock.now().after(PEER_DIRECTORY_INITIAL_WAIT));
    loop {
        if directory
            .dial_target(machine_id, clock.now_unix_ms())
            .is_ok()
        {
            return Ok(());
        }
        tokio::select! {
            biased;
            () = &mut limit => break,
            changed = changes.changed() => if changed.is_err() { break; },
        }
    }
    diagnostics.emit(GatewayDiagnostic::NoPeer);
    Err("the broker peer directory reported no current daemon peer")
}
