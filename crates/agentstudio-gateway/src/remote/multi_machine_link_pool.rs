//! The links behind a `MultiMachineLinkRouter`. Each machine has its own connection, retries
//! and ticket, so one machine's loss, expiry or withdrawal reaches no other.
use super::gateway_link_reconnector::ReconnectTicketSource;
use super::link_session_source::LinkSessionSource;
use super::login_pause::LoginPauseCoordinator;
pub use super::machine_link_tasks::MachineLinkRefusal;
use super::machine_link_tasks::{
    OpenConnection, OwnedTask, keep_link_ticket_fresh, link_session_source, open_machine_link,
};
use super::multi_machine_link_router::MultiMachineLinkRouter;
use super::person_link_ticket_refresh::TicketScope;
use crate::desktop_link_dialer::QuichePeerDirectoryAdapter;
use agentstudio_gateway_core::ports::{
    central_endpoint::CentralEndpointTarget, diagnostic_sink::DiagnosticSink,
};
use agentstudio_gateway_core::remote::central_person_link::CentralPersonLinkClient;
use agentstudio_link_quiche::{GatewayOutput, LinkClock, PeerDirectory};
use agentstudio_link_wire::ConnectionNumber;
use futures_util::Stream;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use tokio::sync::mpsc;
use workspace_ids::MachineId;

/// One machine's link and everything that keeps it. The tasks are declared before the
/// connection, so none of them sees it left.
struct MachineLinkSlot {
    /// Tells this link from one that replaced it.
    opened: LinkOpening,
    source: Arc<LinkSessionSource>,
    /// The connection serving this machine's calls. Absent while the link is lost.
    serving: Option<ConnectionNumber>,
    _reconnector: OwnedTask,
    _refresher: OwnedTask,
    _refresh_now: mpsc::Sender<()>,
    _handoff: OwnedTask,
    _connection: OpenConnection,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct LinkOpening(u64);

#[derive(Default)]
struct PoolSlots {
    openings: u64,
    by_machine: HashMap<MachineId, MachineLinkSlot>,
}

type SharedSlots = Arc<Mutex<PoolSlots>>;

fn lock(slots: &Mutex<PoolSlots>) -> MutexGuard<'_, PoolSlots> {
    slots.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Opens, keeps and closes the link of each machine the router serves.
pub struct MultiMachineLinkPool {
    router: MultiMachineLinkRouter,
    directory: PeerDirectory,
    clock: Arc<dyn LinkClock>,
    diagnostics: Arc<dyn DiagnosticSink>,
    login_pause: Arc<LoginPauseCoordinator>,
    slots: SharedSlots,
}

impl MultiMachineLinkPool {
    /// A pool with no links. Machines are dialed by their records in `directory`.
    pub fn new(
        router: MultiMachineLinkRouter,
        directory: PeerDirectory,
        clock: Arc<dyn LinkClock>,
        diagnostics: Arc<dyn DiagnosticSink>,
    ) -> Self {
        Self {
            router,
            directory,
            clock,
            diagnostics,
            login_pause: Arc::new(LoginPauseCoordinator::new()),
            slots: SharedSlots::default(),
        }
    }

    /// The router these links serve. A clone serves the same links.
    pub fn router(&self) -> &MultiMachineLinkRouter {
        &self.router
    }

    /// Serves the machine `scope` names, in place of any earlier link to it, once its daemon
    /// accepts a ticket from `client`. From then on the link is dialed again after a loss and
    /// its ticket kept fresh, both through `client`, until the machine is withdrawn. A call
    /// that fails or is dropped changes nothing the router serves.
    pub async fn connect_machine<T: CentralEndpointTarget>(
        &self,
        client: Arc<CentralPersonLinkClient<T>>,
        scope: TicketScope,
    ) -> Result<(), MachineLinkRefusal> {
        let machine_id = scope.machine_id.clone();
        let dialed = ticket_machine_id(&machine_id).ok_or(MachineLinkRefusal::MachineId)?;
        let issued = client
            .issue_machine_capability_ticket(machine_id.clone(), scope.workspace_ids.clone())
            .await?;
        let link = open_machine_link(
            dialed,
            issued.ticket,
            QuichePeerDirectoryAdapter(self.directory.clone()),
            self.clock.clone(),
        )
        .await?;

        // Held to the end: the link's outputs find its slot here, so a loss told meanwhile is
        // seen once the slot is in place.
        let mut slots = lock(&self.slots);
        slots.openings += 1;
        let opened = LinkOpening(slots.openings);
        let outputs = ServingOutputs {
            slots: Arc::downgrade(&self.slots),
            router: self.router.clone(),
            machine_id: machine_id.clone(),
            opened,
        };
        let dialer = super::observation_dialer::ObservationDialer {
            machine: dialed,
            tickets: ReconnectTicketSource::Central {
                client: client.clone(),
                scope: scope.clone(),
            },
            directory: QuichePeerDirectoryAdapter(self.directory.clone()),
            clock: self.clock.clone(),
            addresses: Arc::new(self.router.addresses().clone()),
            diagnostics: self.diagnostics.clone(),
            login_pause: self.login_pause.clone(),
        };
        let source = Arc::new(dialer.install(link_session_source(
            link.gateway.clone(),
            link.connection,
            outputs.follow(link.outputs),
            Arc::new(self.router.addresses().clone()),
            self.clock.clone(),
        )));
        let tickets = ReconnectTicketSource::Central {
            client: client.clone(),
            scope: scope.clone(),
        };
        let reconnector =
            link.redial
                .keep_connected(tickets, self.diagnostics.clone(), self.login_pause.clone());
        let refresher = keep_link_ticket_fresh(
            link.renewal,
            client,
            self.diagnostics.clone(),
            self.clock.clone(),
            scope,
            issued.expires_at_ms,
            link.refresh_requests,
            self.login_pause.clone(),
        );
        let slot = MachineLinkSlot {
            opened,
            source: source.clone(),
            serving: Some(link.connection),
            _reconnector: reconnector,
            _refresher: refresher,
            _refresh_now: link.refresh_now,
            _handoff: link.handoff,
            _connection: link.open_connection,
        };
        let replaced = slots.by_machine.insert(machine_id.clone(), slot);
        self.router.install_link(machine_id, source);
        drop(slots);
        drop(replaced);
        Ok(())
    }

    /// Stops this pool's link to `machine_id` and makes the machine unavailable, unless another
    /// pool's link serves it by now. The other machines keep serving.
    /// A `connect_machine` still under way is its caller's to drop.
    pub fn withdraw_machine(&self, machine_id: &MachineId) {
        let mut slots = lock(&self.slots);
        let withdrawn = slots.by_machine.remove(machine_id);
        if let Some(slot) = &withdrawn {
            self.router.withdraw_link_if_same(machine_id, &slot.source);
        }
        drop(slots);
        drop(withdrawn);
    }
}

/// A clone of the router can outlive the pool, and must not serve links nobody keeps.
impl Drop for MultiMachineLinkPool {
    fn drop(&mut self) {
        let mut slots = lock(&self.slots);
        let closing = std::mem::take(&mut slots.by_machine);
        for (machine_id, slot) in &closing {
            self.router.withdraw_link_if_same(machine_id, &slot.source);
        }
        drop(slots);
        drop(closing);
    }
}

/// The same machine as a ticket names it.
fn ticket_machine_id(machine_id: &MachineId) -> Option<workspace_capability_ticket::MachineId> {
    let named: uuid::Uuid = machine_id.to_string().parse().ok()?;
    workspace_capability_ticket::MachineId::from_bytes(*named.as_bytes()).ok()
}

/// Takes a machine out of the router while its link is lost. Its source would otherwise save
/// a command until the link is back (`SessionCommandOutcome::Waiting`), and on a screen of
/// several machines a call to one that is away fails at once.
struct ServingOutputs {
    slots: Weak<Mutex<PoolSlots>>,
    router: MultiMachineLinkRouter,
    machine_id: MachineId,
    opened: LinkOpening,
}

impl ServingOutputs {
    /// The link's outputs for its source. A loss is told to the router before the source sees
    /// it. A return is told after: the source asks for the next output once it took the last.
    fn follow(
        self,
        outputs: mpsc::Receiver<GatewayOutput>,
    ) -> impl Stream<Item = GatewayOutput> + Send + 'static {
        futures_util::stream::unfold(
            (self, outputs, None),
            |(serving, mut outputs, taken_in)| async move {
                if let Some(connection) = taken_in {
                    serving.returned(connection);
                }
                let output = outputs.recv().await?;
                let returning = match &output {
                    GatewayOutput::ConnectionLost { connection } => {
                        serving.lost(*connection);
                        None
                    }
                    GatewayOutput::WorkspaceTicketAccepted { connection, .. } => Some(*connection),
                    _ => None,
                };
                Some((output, (serving, outputs, returning)))
            },
        )
    }

    fn lost(&self, connection: ConnectionNumber) {
        self.on_slot(|slot| {
            if slot.serving == Some(connection) {
                slot.serving = None;
                self.router
                    .withdraw_link_if_same(&self.machine_id, &slot.source);
            }
        });
    }

    fn returned(&self, connection: ConnectionNumber) {
        self.on_slot(|slot| {
            if slot.serving.is_none() {
                slot.serving = Some(connection);
                self.router
                    .install_link_if_vacant(self.machine_id.clone(), slot.source.clone());
            }
        });
    }

    /// Runs `change` on this link's slot, unless it was withdrawn or replaced.
    fn on_slot(&self, change: impl FnOnce(&mut MachineLinkSlot)) {
        let Some(slots) = self.slots.upgrade() else {
            return;
        };
        let mut slots = lock(&slots);
        if let Some(slot) = slots
            .by_machine
            .get_mut(&self.machine_id)
            .filter(|slot| slot.opened == self.opened)
        {
            change(slot);
        }
    }
}
