use crate::session_workspace_directory::SessionWorkspaceDirectory;
use agentstudio_link_quiche::{LinkClock, daemon_source::WorkspaceBinding};
use agentstudio_link_wire::SessionRef;
use agentstudio_router_broker::{
    MAX_BINDINGS, MAX_BINDINGS_PER_CHUNK,
    broker_wire::{
        Binding, BrokerOpeningRequest, WorkspaceBindingBrokerEvent as Event, read_feed,
        write_control,
    },
    is_v7,
    peer_transport::BrokerEndpoint,
};
use std::{
    collections::BTreeMap,
    io,
    sync::{Arc, PoisonError, RwLock},
    time::Duration,
};
use tokio::sync::watch;
use uuid::Uuid;
use workspace_capability_ticket::WorkspaceId;

type Address = (String, String, String);
#[derive(Default)]
struct Table {
    entries: BTreeMap<Address, (u64, WorkspaceId)>,
    epoch: Option<Uuid>,
    revision: u64,
    next_chunk: u32,
    ready: bool,
}
fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
impl Table {
    fn update(&mut self, binding: Binding) -> io::Result<()> {
        let Binding {
            service_id,
            endpoint_id,
            session_id,
            workspace_id,
            attachment_generation,
        } = binding;
        if attachment_generation == 0
            || service_id.is_empty()
            || endpoint_id.is_empty()
            || session_id.is_empty()
            || session_id.len() > 4096
            || session_id.contains('\0')
        {
            return Err(invalid());
        }
        let key = (session_id, service_id, endpoint_id);
        if let Some((previous, _)) = self.entries.get(&key)
            && (!self.ready || *previous > attachment_generation)
        {
            return Err(invalid());
        }
        match workspace_id {
            Some(id) => {
                let workspace = WorkspaceId::from_bytes(*id.as_bytes()).map_err(|_| invalid())?;
                self.entries.insert(key, (attachment_generation, workspace));
                if self.entries.len() > MAX_BINDINGS {
                    return Err(invalid());
                }
            }
            None if self.ready => {
                self.entries.remove(&key);
            }
            None => return Err(invalid()),
        }
        Ok(())
    }
    fn apply(&mut self, event: Event) -> io::Result<()> {
        match event {
            Event::SnapshotChunk {
                broker_epoch,
                revision,
                chunk_index,
                last,
                bindings,
            } if !self.ready
                && is_v7(broker_epoch)
                && self.next_chunk == chunk_index
                && bindings.len() <= MAX_BINDINGS_PER_CHUNK
                && (last || !bindings.is_empty()) =>
            {
                if self.epoch.is_some()
                    && (self.epoch != Some(broker_epoch) || self.revision != revision)
                {
                    return Err(invalid());
                }
                self.epoch = Some(broker_epoch);
                self.revision = revision;
                self.next_chunk = chunk_index.checked_add(1).ok_or_else(invalid)?;
                for binding in bindings {
                    self.update(binding)?;
                }
                self.ready = last;
            }
            Event::BindingChanged {
                broker_epoch,
                revision,
                binding,
            } if self.ready
                && self.epoch == Some(broker_epoch)
                && self.revision.checked_add(1) == Some(revision) =>
            {
                self.update(binding)?;
                self.revision = revision;
            }
            _ => return Err(invalid()),
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct RouterWorkspaceBindingClient {
    table: Arc<RwLock<Table>>,
    wake: watch::Sender<u64>,
}
impl Default for RouterWorkspaceBindingClient {
    fn default() -> Self {
        Self {
            table: Arc::default(),
            wake: watch::channel(0).0,
        }
    }
}
impl SessionWorkspaceDirectory for RouterWorkspaceBindingClient {
    fn workspace_of(&self, session: &SessionRef) -> Option<WorkspaceId> {
        match self.follow_binding(session) {
            WorkspaceBinding::Ready(workspace) => workspace,
            WorkspaceBinding::Unavailable => None,
        }
    }
    fn follow_binding(&self, session: &SessionRef) -> WorkspaceBinding {
        let Ok(table) = self.table.read() else {
            return WorkspaceBinding::Unavailable;
        };
        if !table.ready {
            return WorkspaceBinding::Unavailable;
        }
        // Link v1 carries the attachment generation but no endpoint. Never pick an
        // arbitrary provider when multiple bindings could match that address.
        let lower = (session.session_id.clone(), String::new(), String::new());
        let mut matches = table
            .entries
            .range(lower..)
            .take_while(|((id, _, _), _)| id == &session.session_id)
            .filter_map(|(_, (history, workspace))| {
                (*history == session.history).then_some(*workspace)
            });
        let first = matches.next();
        WorkspaceBinding::Ready(first.filter(|_| matches.next().is_none()))
    }
    fn subscribe_changes(&self) -> Option<watch::Receiver<u64>> {
        Some(self.wake.subscribe())
    }
}
struct ClearOnLoss<'a>(&'a RouterWorkspaceBindingClient);
impl Drop for ClearOnLoss<'_> {
    fn drop(&mut self) {
        self.0.clear();
    }
}
impl RouterWorkspaceBindingClient {
    fn clear(&self) {
        *self.table.write().unwrap_or_else(PoisonError::into_inner) = Table::default();
        self.wake.send_modify(|v| *v = v.wrapping_add(1));
    }
    pub async fn subscribe_once(
        &self,
        endpoint: &BrokerEndpoint,
        machine_id: Uuid,
        clock: &dyn LinkClock,
    ) -> io::Result<()> {
        self.clear();
        let _clear = ClearOnLoss(self);
        let mut pending = Table::default();
        let initial = async {
            let mut socket = endpoint.connect().await?;
            write_control(
                &mut socket,
                &BrokerOpeningRequest::SubscribeSessionWorkspaceBindings {
                    protocol_version: 1,
                    machine_id,
                },
            )
            .await?;
            while !pending.ready {
                pending.apply(read_feed(&mut socket).await?)?;
            }
            Ok::<_, io::Error>(socket)
        };
        let mut socket = tokio::select! {
        result=initial=>result?,
        ()=clock.sleep_until(clock.now().after(Duration::from_secs(5)))=>return Err(io::ErrorKind::TimedOut.into())
        };
        *self.table.write().map_err(|_| invalid())? = pending;
        self.wake.send_modify(|_| {});
        loop {
            let event = read_feed(&mut socket).await?;
            self.table.write().map_err(|_| invalid())?.apply(event)?;
            self.wake.send_modify(|_| {});
        }
    }
    pub async fn run(&self, endpoint: &BrokerEndpoint, machine_id: Uuid, clock: &dyn LinkClock) {
        let mut delay = 1;
        loop {
            let _loss = self.subscribe_once(endpoint, machine_id, clock).await;
            clock
                .sleep_until(clock.now().after(Duration::from_secs(delay)))
                .await;
            delay = (delay * 2).min(30);
        }
    }
}
#[cfg(test)]
#[path = "router_workspace_binding_test.rs"]
mod tests;
