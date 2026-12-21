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
use std::{io, sync::Arc, time::Duration};
use uuid::Uuid;
use workspace_capability_ticket::MachineId;

use crate::desktop_link_dialer::QuichePeerDirectoryAdapter;
use agentstudio_gateway_core::ports::peer_directory::{
    PeerDirectoryPort, PeerDirectorySource, PeerFloorGuard,
};
pub async fn wait_for_initial_peer(
    directory: &PeerDirectory,
    machine_id: MachineId,
    clock: &dyn LinkClock,
) -> Result<(), &'static str> {
    agentstudio_gateway_core::ports::peer_directory::wait_for_initial_peer(
        &QuichePeerDirectoryAdapter(directory.clone()),
        machine_id,
        clock,
        &crate::desktop_diagnostics::StderrDiagnosticSink,
    )
    .await
}
pub struct BrokerPeerDirectoryFeed {
    endpoint: BrokerEndpoint,
    target: Uuid,
    clock: Arc<dyn LinkClock>,
    directory: QuichePeerDirectoryAdapter,
    floors: PeerFloorGuard,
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
/// Each connection starts with a fresh epoch. Generation floors outlive the connection.
struct BrokerSubscription<'a> {
    floors: &'a mut PeerFloorGuard,
    socket: agentstudio_router_broker::peer_transport::BrokerStream,
    epoch: Option<Uuid>,
}
impl PeerDirectorySource for BrokerSubscription<'_> {
    type Error = io::Error;
    fn next_event(&mut self) -> futures_util::future::BoxFuture<'_, io::Result<Event>> {
        Box::pin(async move {
            decode_update(
                read_feed(&mut self.socket).await?,
                &mut self.epoch,
                self.floors,
            )
        })
    }
}
fn decode_update(
    update: Update,
    epoch: &mut Option<Uuid>,
    floors: &PeerFloorGuard,
) -> io::Result<Event> {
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
                if !floors.check_floor(row, false) || !seen.insert(row.machine_id) {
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
            if !floors.check_floor(&record, true) {
                return Err(invalid());
            }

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
    Ok(event)
}
fn apply(
    directory: &dyn PeerDirectoryPort,
    floors: &mut PeerFloorGuard,
    event: Event,
) -> io::Result<()> {
    directory.apply(event.clone()).map_err(|_| invalid())?;
    floors.record_applied(event);
    Ok(())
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
            directory: QuichePeerDirectoryAdapter(directory),
            floors: PeerFloorGuard::default(),
        }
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
            let mut updates = BrokerSubscription {
                floors: &mut self.floors,
                socket,
                epoch: None,
            };
            let snapshot = updates.next_event().await?;
            Ok::<_, io::Error>((updates, snapshot))
        };
        let (mut updates, snapshot) = tokio::select! {
            result = opening => result?,
            () = self.clock.sleep_until(self.clock.now().after(Duration::from_secs(5))) => {
                return Err(io::ErrorKind::TimedOut.into());
            }
        };
        apply(&self.directory, updates.floors, snapshot)?;
        loop {
            let event = updates.next_event().await?;
            apply(&self.directory, updates.floors, event)?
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
struct Reset(QuichePeerDirectoryAdapter);
impl Drop for Reset {
    fn drop(&mut self) {
        self.0.reset_subscription();
    }
}

#[cfg(test)]
#[path = "broker_peer_directory_feed_test.rs"]
mod tests;
