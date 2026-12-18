use agentstudio_link_core::{
    DirectoryFeedEvent as Event, PeerIdentityAlgorithm, PeerIdentityRecord as Record,
};
use agentstudio_link_quiche::{LinkClock, PeerDirectory};
use agentstudio_router_broker::{
    broker_wire::{
        BrokerOpeningRequest, BrokerPeerRecord, PeerDirectoryBrokerEvent as Update, read_feed,
        write_control,
    },
    is_v7,
    peer_transport::BrokerEndpoint,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::{collections::BTreeMap, io, sync::Arc, time::Duration};
use uuid::Uuid;
use workspace_capability_ticket::MachineId;

const PEER_DIRECTORY_INITIAL_WAIT: Duration = Duration::from_secs(10);

/// Subscribe before checking the directory so a concurrent first snapshot cannot be lost.
pub async fn wait_for_initial_peer(
    directory: &PeerDirectory,
    machine_id: MachineId,
    clock: &dyn LinkClock,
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
    eprintln!("gateway-link-refused stage=peer-directory reason=no-peer");
    Err("the broker peer directory reported no current daemon peer")
}

pub struct BrokerPeerDirectoryFeed {
    endpoint: BrokerEndpoint,
    target: Uuid,
    clock: Arc<dyn LinkClock>,
    directory: PeerDirectory,
    floors: BTreeMap<Uuid, Record>,
}
fn invalid() -> io::Error {
    io::Error::from(io::ErrorKind::InvalidData)
}
fn record(row: BrokerPeerRecord) -> io::Result<Record> {
    if row.serving_generation == 0 || row.udp_addr.port() == 0 || !row.udp_addr.ip().is_loopback() {
        return Err(invalid());
    }
    Ok(Record {
        algorithm: PeerIdentityAlgorithm::MlDsa65,
        public_key: STANDARD
            .decode(row.ml_dsa65_public_key_base64)
            .map_err(|_| invalid())?,
        identity_key_id: row.identity_key_id,
        generation: row.serving_generation,
        machine_id: row.machine_id,
        organization_id: row.organization_id,
        address: row.udp_addr,
        not_after_unix_ms: row.not_after_unix_ms,
    })
}
impl BrokerPeerDirectoryFeed {
    pub fn new(
        endpoint: BrokerEndpoint,
        target: Uuid,
        clock: Arc<dyn LinkClock>,
        directory: PeerDirectory,
    ) -> Self {
        Self {
            endpoint,
            target,
            clock,
            directory,
            floors: BTreeMap::new(),
        }
    }
    fn check_floor(&self, row: &Record, delta: bool) -> io::Result<()> {
        if let Some(last) = self.floors.get(&row.machine_id) {
            if row.generation < last.generation {
                return Err(invalid());
            }
            if row.generation == last.generation {
                let mut renewed = last.clone();
                renewed.not_after_unix_ms = last.not_after_unix_ms.max(row.not_after_unix_ms);
                if delta || &renewed != row {
                    return Err(invalid());
                }
            }
        }
        Ok(())
    }
    fn apply(&mut self, update: Update, epoch: &mut Option<Uuid>) -> io::Result<()> {
        let id = |id: Uuid| MachineId::from_bytes(*id.as_bytes()).map_err(|_| invalid());
        let event = match update {
            Update::Snapshot {
                broker_epoch,
                cursor: 1,
                entries,
            } if is_v7(broker_epoch) && entries.len() <= 64 && epoch.is_none() => {
                let records = entries
                    .into_iter()
                    .map(record)
                    .collect::<io::Result<Vec<_>>>()?;
                let mut seen = std::collections::BTreeSet::new();
                for row in &records {
                    self.check_floor(row, false)?;
                    if !seen.insert(row.machine_id) {
                        return Err(invalid());
                    }
                }
                *epoch = Some(broker_epoch);
                Event::Snapshot { cursor: 1, records }
            }
            Update::PeerIdentityChanged {
                broker_epoch,
                cursor,
                entry,
            } if *epoch == Some(broker_epoch) => {
                let record = record(entry)?;
                self.check_floor(&record, true)?;
                Event::PeerIdentityChanged { cursor, record }
            }
            Update::PeerLeaseRenewed {
                broker_epoch,
                cursor,
                machine_id,
                identity_key_id,
                serving_generation,
                not_after_unix_ms,
            } if *epoch == Some(broker_epoch) => Event::PeerLeaseRenewed {
                cursor,
                machine_id: id(machine_id)?,
                identity_key_id,
                generation: serving_generation,
                not_after_unix_ms,
            },
            Update::PeerWithdrawn {
                broker_epoch,
                cursor,
                machine_id,
            } if *epoch == Some(broker_epoch) => Event::PeerWithdrawn {
                cursor,
                machine_id: id(machine_id)?,
            },
            _ => return Err(invalid()),
        };
        self.directory.apply(event.clone()).map_err(|_| invalid())?;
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
        Ok(())
    }
    pub async fn subscribe_once(&mut self) -> io::Result<()> {
        self.directory.reset_subscription();
        let _reset = Reset(self.directory.clone());
        let opening = async {
            let mut socket = self.endpoint.connect().await?;
            write_control(
                &mut socket,
                &BrokerOpeningRequest::SubscribePeerDirectory {
                    protocol_version: 1,
                    target_machine_id: self.target,
                },
            )
            .await?;
            let snapshot = read_feed(&mut socket).await?;
            Ok::<_, io::Error>((socket, snapshot))
        };
        let (mut socket, snapshot) = tokio::select! {
        result=opening=>result?,
        ()=self.clock.sleep_until(self.clock.now().after(Duration::from_secs(5)))=>return Err(io::ErrorKind::TimedOut.into())
        };
        let mut epoch = None;
        self.apply(snapshot, &mut epoch)?;
        loop {
            self.apply(read_feed(&mut socket).await?, &mut epoch)?;
        }
    }
    pub async fn run(mut self) {
        let mut delay = 1;
        loop {
            let _loss = self.subscribe_once().await;
            self.clock
                .sleep_until(self.clock.now().after(Duration::from_secs(delay)))
                .await;
            delay = (delay * 2).min(30);
        }
    }
}
struct Reset(PeerDirectory);
impl Drop for Reset {
    fn drop(&mut self) {
        self.0.reset_subscription();
    }
}

#[cfg(test)]
#[path = "broker_peer_directory_feed_test.rs"]
mod tests;
