//! Starting the two ends on stock tokio-quiche: the daemon listens, the
//! gateway dials. Each accepted or dialled connection gets its own
//! `LinkQuicApp`; the gateway's machines live in one shared `GatewayLink`
//! across connections.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use agentstudio_link_core::PeerIdentity;
use agentstudio_link_wire::wire_limits::IDENTITY_NOT_CURRENT_CLOSE_CODE;
use agentstudio_link_wire::{ConnectionNumber, WorkspaceTicketBytes};
use futures_util::StreamExt;
use tokio::net::UdpSocket;
use tokio::sync::watch;
use tokio_quiche::{ConnectionParams, listen};
#[cfg(any(test, feature = "test-support"))]
use tokio_quiche::{QuicResult, quic::connect_with_config, socket::Socket};
use tokio_quiche::{metrics::DefaultMetrics, settings::Hooks};

use crate::daemon_authority::DaemonAuthority;
use crate::daemon_link::{
    ConnectionTicketGate, DaemonCommand, DaemonLink, DaemonStats, LinkSerial, PAGE_RECORDS_KEPT,
    ScriptedSource,
};
use crate::gateway_link::{GatewayLink, GatewayStats};
use crate::link_clock::{LinkClock, instant_at_unix_ms};
use crate::link_transport::LinkTransport;
use crate::ml_dsa_identity::MlDsa65DaemonIdentity;
use crate::negative_controls::NegativeControls;
use crate::output_queue::GatewayOutputs;
use crate::peer_directory_feed::PeerDirectory;
use crate::peer_errors::PeerError;
use crate::quiche_app::{LinkQuicApp, LinkSide};
use crate::shim_messages::GatewayCommand;
use crate::tls_pin_hook::{DaemonTlsHook, unread_paths};
use crate::tls_pin_hook::{HandshakeProof, PresentationRefusal};
use crate::transport_settings::LinkEndpointRole;
use crate::transport_settings::{EffectiveQuicheConfigReceipt, WindowProfile, link_quic_settings};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The gateway's handle: commands in, outputs out, counters to read.
#[derive(Clone)]
pub struct GatewayHandle {
    link: Arc<Mutex<GatewayLink>>,
    wake: Arc<watch::Sender<u64>>,
    clock: Arc<dyn LinkClock>,
}

impl GatewayHandle {
    pub fn new(clock: Arc<dyn LinkClock>, controls: NegativeControls) -> (Self, GatewayOutputs) {
        let (link, mut receiver) = GatewayLink::new(clock.clone(), controls);
        let link = Arc::new(Mutex::new(link));
        let wake = Arc::new(watch::channel(0).0);
        // The shim's reading drives what the link still owes it: no
        // transport turn and no extra call is needed after a connection
        // closes into a full queue. Commands still waiting (an ask held
        // back behind the floor refusals held) wake the binding for a turn.
        // Weak, so the receiver never keeps a dropped gateway alive.
        let owed_link: Weak<Mutex<GatewayLink>> = Arc::downgrade(&link);
        let owed_wake: Weak<watch::Sender<u64>> = Arc::downgrade(&wake);
        receiver.deliver_owed_outputs_on_take(Arc::new(move || {
            let Some(link) = owed_link.upgrade() else {
                return;
            };
            let commands_waiting = {
                let mut link = lock(&link);
                link.deliver_owed_outputs();
                link.has_commands_waiting()
            };
            if commands_waiting && let Some(wake) = owed_wake.upgrade() {
                wake.send_modify(|count| *count += 1);
            }
        }));
        (Self { link, wake, clock }, receiver)
    }

    /// Speak another wire version (V6: one the daemon does not serve).
    pub fn wire_version(&self) -> agentstudio_link_wire::WireVersion {
        lock(&self.link).wire_version()
    }
    pub fn set_wire_version(&self, version: agentstudio_link_wire::WireVersion) {
        lock(&self.link).set_wire_version(version);
    }

    pub fn send(&self, command: GatewayCommand) {
        lock(&self.link).push_command(command);
        self.wake.send_modify(|count| *count += 1);
    }

    pub fn stats(&self) -> GatewayStats {
        lock(&self.link).stats().clone()
    }

    /// The shim took outputs: hand it what the link still owes, with or
    /// without a connection driving the link.
    pub fn deliver_owed_outputs(&self) {
        lock(&self.link).deliver_owed_outputs();
    }

    /// Now, on the clock the gateway was given.
    pub fn now(&self) -> agentstudio_link_core::LinkInstant {
        self.clock.now()
    }

    pub fn current_connection(&self) -> Option<ConnectionNumber> {
        lock(&self.link).current_connection()
    }

    /// A side for one dialled connection, for any transport binding.
    pub fn side_for(&self, number: ConnectionNumber) -> (GatewaySide, watch::Receiver<u64>) {
        (
            GatewaySide {
                link: self.link.clone(),
                number,
                introduction: None,
                clock: self.clock.clone(),
            },
            self.wake.subscribe(),
        )
    }

    /// A side for one introduced connection, cut and closed the moment
    /// `pin` stops being current in `directory`.
    pub(crate) fn introduced_side_for(
        &self,
        number: ConnectionNumber,
        pin: PeerIdentity,
        directory: PeerDirectory,
    ) -> (GatewaySide, watch::Receiver<u64>) {
        let (mut side, wake) = self.side_for(number);
        side.introduction = Some(IntroducedPin {
            pin,
            directory,
            cut: false,
        });
        (side, wake)
    }

    pub fn dial(&self) -> Option<ConnectionNumber> {
        lock(&self.link).dial()
    }

    /// Dials the next connection, which presents `ticket` after its hello.
    pub fn dial_presenting(&self, ticket: WorkspaceTicketBytes) -> Option<ConnectionNumber> {
        lock(&self.link).dial_presenting(ticket)
    }

    pub fn clock(&self) -> &Arc<dyn LinkClock> {
        &self.clock
    }

    pub fn dial_failed(&self, number: ConnectionNumber) {
        lock(&self.link).dial_failed(number);
    }
}

/// What an introduced connection is pinned to.
struct IntroducedPin {
    pin: PeerIdentity,
    directory: PeerDirectory,
    /// Set once the pin stopped being current: the connection is cut.
    cut: bool,
}

/// The gateway side of one connection.
pub struct GatewaySide {
    link: Arc<Mutex<GatewayLink>>,
    number: ConnectionNumber,
    introduction: Option<IntroducedPin>,
    clock: Arc<dyn LinkClock>,
}

impl GatewaySide {
    /// The release barrier of an introduced connection, run before any
    /// read or write: once its pin is not current, the link stops admitting
    /// reads on it and shows nothing more it delivers (R40).
    fn check_pin(&mut self) {
        let Some(introduction) = self.introduction.as_mut() else {
            return;
        };
        if introduction.cut {
            return;
        }
        let now = self.clock.now_unix_ms();
        if let Err(reason) = introduction.directory.check_current(&introduction.pin, now) {
            introduction.cut = true;
            lock(&self.link).identity_not_current(self.number, reason);
        }
    }
}

impl LinkSide for GatewaySide {
    fn on_established(&mut self, transport: &mut dyn LinkTransport) {
        lock(&self.link).established(self.number, transport);
    }

    fn on_packets(&mut self, transport: &mut dyn LinkTransport) {
        self.check_pin();
        lock(&self.link).read(self.number, transport, true);
    }

    fn on_turn(&mut self, transport: &mut dyn LinkTransport, local_wake: bool) {
        self.check_pin();
        lock(&self.link).turn(self.number, transport, local_wake);
    }

    fn on_closed(&mut self) {
        lock(&self.link).lost(self.number);
    }

    fn next_wake_at(&self) -> Option<agentstudio_link_core::LinkInstant> {
        let link = lock(&self.link).next_deadline();
        let Some(peer) = self.introduction.as_ref().filter(|peer| !peer.cut) else {
            return link;
        };
        let expiry = instant_at_unix_ms(&*self.clock, peer.directory.current_expiry(&peer.pin));
        Some(link.map_or(expiry, |deadline| deadline.min(expiry)))
    }

    fn wanted(&self) -> bool {
        !lock(&self.link).is_retired(self.number)
    }

    fn close_request(&self) -> Option<u64> {
        self.introduction
            .as_ref()
            .filter(|introduction| introduction.cut)
            .map(|_| IDENTITY_NOT_CURRENT_CLOSE_CODE)
    }

    fn on_introduced(&mut self, proof: HandshakeProof) {
        lock(&self.link).peer_proved(self.number, proof);
    }

    fn on_introduction_refused(&mut self, refusal: PresentationRefusal) {
        // The binding closes the refused connection itself.
        lock(&self.link).introduction_refused(self.number, refusal);
    }
}

/// One daemon connection's queue of harness commands.
type CommandQueue = Mutex<VecDeque<DaemonCommand>>;

/// The daemon's handle: commands for the current connection, its counters,
/// and the scripted source.
#[derive(Clone)]
pub struct DaemonHandle {
    /// One command queue per live connection: a command goes to every
    /// connection, and only the one serving its session or request acts.
    queues: Arc<Mutex<Vec<Weak<CommandQueue>>>>,
    stats: Arc<Mutex<DaemonStats>>,
    wake: Arc<watch::Sender<u64>>,
    controls: NegativeControls,
    source: Arc<Mutex<dyn ScriptedSource>>,
    /// The ticket authority and the identity generation this daemon's
    /// certificate carries, when it checks workspace tickets (gw/DEL-08).
    ticket_authority: Option<(DaemonAuthority, u64)>,
    /// The serial the next accepted connection gets.
    next_serial: Arc<AtomicU64>,
}

impl DaemonHandle {
    #[cfg(any(test, feature = "test-support"))]
    pub fn new(source: Arc<Mutex<dyn ScriptedSource>>, controls: NegativeControls) -> Self {
        Self::create(source, controls)
    }
    fn create(source: Arc<Mutex<dyn ScriptedSource>>, controls: NegativeControls) -> Self {
        let (wake, _) = watch::channel(0);
        Self {
            queues: Arc::new(Mutex::new(Vec::new())),
            stats: Arc::new(Mutex::new(DaemonStats::default())),
            wake: Arc::new(wake),
            controls,
            source,
            ticket_authority: None,
            next_serial: Arc::new(AtomicU64::new(1)),
        }
    }

    /// A daemon that serves no read before the gateway presents a workspace
    /// ticket `authority` verifies, on a certificate of identity generation
    /// `serving_generation`.
    pub fn new_with_authority(
        source: Arc<Mutex<dyn ScriptedSource>>,
        controls: NegativeControls,
        authority: DaemonAuthority,
        serving_generation: u64,
    ) -> Self {
        Self {
            ticket_authority: Some((authority, serving_generation)),
            ..Self::create(source, controls)
        }
    }

    fn authority_wake(&self) -> Option<watch::Receiver<u64>> {
        self.ticket_authority
            .as_ref()
            .map(|(authority, _)| authority.subscribe())
    }

    pub fn send(&self, command: DaemonCommand) {
        let mut queues = lock(&self.queues);
        queues.retain(|queue| queue.strong_count() > 0);
        for queue in queues.iter().filter_map(Weak::upgrade) {
            lock(&queue).push_back(command.clone());
        }
        drop(queues);
        self.wake.send_modify(|count| *count += 1);
    }

    pub fn stats(&self) -> DaemonStats {
        lock(&self.stats).clone()
    }

    /// A side for one accepted connection, for any transport binding.
    pub fn side(&self) -> (DaemonSide, watch::Receiver<u64>) {
        let commands = Arc::new(Mutex::new(VecDeque::new()));
        lock(&self.queues).push(Arc::downgrade(&commands));
        let link = match &self.ticket_authority {
            Some((authority, serving_generation)) => DaemonLink::with_ticket_gate(
                self.controls,
                ConnectionTicketGate::new(authority.clone(), *serving_generation),
            ),
            None => DaemonLink::new(self.controls),
        }
        .with_serial(LinkSerial(self.next_serial.fetch_add(1, Ordering::Relaxed)));
        (
            DaemonSide {
                link,
                handle: self.clone(),
                commands,
                admission: None,
            },
            self.wake.subscribe(),
        )
    }
}

/// The daemon side of one connection.
pub struct DaemonSide {
    link: DaemonLink,
    handle: DaemonHandle,
    commands: Arc<Mutex<VecDeque<DaemonCommand>>>,
    admission: Option<ConnectionAdmission>,
}

impl DaemonSide {
    fn publish_stats(&self) {
        let mut stats = lock(&self.handle.stats);
        let current = self.link.stats();
        stats.merge_connection(current, PAGE_RECORDS_KEPT);
    }
}

impl LinkSide for DaemonSide {
    fn on_established(&mut self, _transport: &mut dyn LinkTransport) {}

    fn on_packets(&mut self, transport: &mut dyn LinkTransport) {
        let source = self.handle.source.clone();
        let mut source = lock(&source);
        self.link.read(transport, &mut *source);
        drop(source);
        self.publish_stats();
    }

    fn on_turn(&mut self, transport: &mut dyn LinkTransport, _local_wake: bool) {
        let commands: Vec<DaemonCommand> = lock(&self.commands).drain(..).collect();
        let source = self.handle.source.clone();
        let mut source = lock(&source);
        self.link.turn(transport, &mut *source, commands);
        drop(source);
        self.publish_stats();
    }

    fn on_closed(&mut self) {
        // Every read and follow the connection served stops upstream (R9).
        let source = self.handle.source.clone();
        let mut source = lock(&source);
        self.link.connection_closed(&mut *source);
        drop(source);
        self.prune_queue();
    }

    fn next_wake_at(&self) -> Option<agentstudio_link_core::LinkInstant> {
        self.admission_deadline()
            .into_iter()
            .chain(self.read_expiry())
            .min()
    }

    fn wanted(&self) -> bool {
        !self.admission.as_ref().is_some_and(|a| {
            *a.stop.borrow()
                || self
                    .admission_deadline()
                    .is_some_and(|deadline| a.clock.now().has_reached(deadline))
        })
    }

    fn close_request(&self) -> Option<u64> {
        self.link.ticket_close_code()
    }
    fn on_peer_closed(&mut self, application_code: u64) {
        lock(&self.handle.stats).last_peer_close_code = Some(application_code);
    }
}
impl DaemonSide {
    fn prune_queue(&self) {
        lock(&self.handle.queues).retain(|queue| {
            queue.strong_count() > 0 && !std::ptr::eq(queue.as_ptr(), Arc::as_ptr(&self.commands))
        });
    }
    fn admission_deadline(&self) -> Option<agentstudio_link_core::LinkInstant> {
        let admission = self.admission.as_ref()?;
        (self.handle.ticket_authority.is_some() && self.link.stats().tickets_accepted == 0)
            .then_some(admission.deadline)
    }
    fn read_expiry(&self) -> Option<agentstudio_link_core::LinkInstant> {
        // A read's ticket expiry cuts it on time with no packet or command.
        let (authority, _) = self.handle.ticket_authority.as_ref()?;
        let expiry = self.link.earliest_read_expiry_unix_ms()?;
        Some(instant_at_unix_ms(&**authority.clock(), expiry))
    }
}
impl Drop for DaemonSide {
    fn drop(&mut self) {
        self.prune_queue();
    }
}

struct ConnectionAdmission {
    _permit: OwnedSemaphorePermit,
    stop: watch::Receiver<bool>,
    clock: Arc<dyn LinkClock>,
    deadline: agentstudio_link_core::LinkInstant,
}

pub const MAX_ACTIVE_QUIC_CONNECTIONS: usize = 32;

pub struct DaemonServer {
    pub local_addr: SocketAddr,
    pub receipt: EffectiveQuicheConfigReceipt,
    stop: watch::Sender<bool>,
    accept: tokio::task::JoinHandle<()>,
    wake: Arc<watch::Sender<u64>>,
}

impl DaemonServer {
    fn stop_admission(&self) {
        self.stop.send_replace(true);
        self.wake.send_modify(|count| *count += 1);
    }
    pub async fn shutdown(mut self) {
        self.stop_admission();
        let _ = (&mut self.accept).await;
    }
}
impl Drop for DaemonServer {
    fn drop(&mut self) {
        self.stop_admission();
        self.accept.abort();
    }
}
pub async fn start_daemon(
    bind: SocketAddr,
    profile: WindowProfile,
    handle: DaemonHandle,
    identity: &MlDsa65DaemonIdentity,
    clock: Arc<dyn LinkClock>,
) -> Result<DaemonServer, PeerError> {
    let socket = UdpSocket::bind(bind).await?;
    start_bound_daemon(socket, profile, handle, identity, clock)
}

/// Registration proves possession for this socket's actual port before QUIC listens.
pub fn start_bound_daemon(
    socket: UdpSocket,
    profile: WindowProfile,
    handle: DaemonHandle,
    identity: &MlDsa65DaemonIdentity,
    clock: Arc<dyn LinkClock>,
) -> Result<DaemonServer, PeerError> {
    let hook = DaemonTlsHook::new(identity)?;
    let local_addr = socket.local_addr()?;
    let settings = link_quic_settings(
        profile,
        LinkEndpointRole::DaemonListener { bind: local_addr },
    );
    let receipt = EffectiveQuicheConfigReceipt::read(profile, &settings);
    let params = ConnectionParams::new_server(
        settings,
        unread_paths(),
        Hooks {
            connection_hook: Some(Arc::new(hook)),
        },
    );
    let mut accepted = listen([socket], params, DefaultMetrics)?
        .pop()
        .ok_or_else(|| PeerError::Quic("no listener stream".to_owned()))?;
    let (stop, mut stopping) = watch::channel(false);
    let wake = handle.wake.clone();
    let accept = tokio::spawn(async move {
        let slots = Arc::new(Semaphore::new(MAX_ACTIVE_QUIC_CONNECTIONS));
        loop {
            let connection = tokio::select! {
                biased;
                _=stopping.changed()=>break,
                next=accepted.next()=>match next{Some(connection)=>connection,None=>break},
            };
            let Ok(connection) = connection else { continue };
            let Ok(permit) = slots.clone().try_acquire_owned() else {
                lock(&handle.stats).connections_refused_at_capacity += 1;
                continue;
            };
            let (mut side, wake) = handle.side();
            side.admission = Some(ConnectionAdmission {
                _permit: permit,
                stop: stopping.clone(),
                clock: clock.clone(),
                deadline: clock.now().after(std::time::Duration::from_secs(5)),
            });
            let mut app = LinkQuicApp::new(side, wake, clock.clone());
            if let Some(authority_wake) = handle.authority_wake() {
                app = app.with_authority_wake(authority_wake);
            }
            let _running = connection.start(app);
        }
        drop(accepted);
        let _drained = slots
            .acquire_many(u32::try_from(MAX_ACTIVE_QUIC_CONNECTIONS).unwrap_or(u32::MAX))
            .await;
    });
    Ok(DaemonServer {
        local_addr,
        receipt,
        stop,
        accept,
        wake,
    })
}
/// Dials the daemon at `daemon` for the gateway's next connection.
#[cfg(any(test, feature = "test-support"))]
pub async fn connect_gateway(
    handle: &GatewayHandle,
    daemon: SocketAddr,
    profile: WindowProfile,
) -> Result<(ConnectionNumber, EffectiveQuicheConfigReceipt), PeerError> {
    let number = handle.dial().ok_or(PeerError::DialRefused)?;
    let settings = link_quic_settings(profile, LinkEndpointRole::GatewayDialer);
    let receipt = EffectiveQuicheConfigReceipt::read(profile, &settings);
    let result: QuicResult<_> = async {
        let bind: SocketAddr = if daemon.is_ipv6() {
            "[::1]:0".parse()?
        } else {
            "127.0.0.1:0".parse()?
        };
        let socket = UdpSocket::bind(bind).await?;
        socket.connect(daemon).await?;
        let socket: Socket<_, _> = Socket::try_from(socket)?;
        let params = ConnectionParams::new_client(
            settings,
            Some(unread_paths()),
            Hooks {
                connection_hook: Some(Arc::new(crate::tls_pin_hook::UnpinnedHook::new()?)),
            },
        );
        let (side, wake) = handle.side_for(number);
        connect_with_config(
            socket,
            None,
            &params,
            LinkQuicApp::new(side, wake, handle.clock.clone()),
        )
        .await
    }
    .await;
    match result {
        Ok(_connection) => Ok((number, receipt)),
        Err(error) => {
            handle.dial_failed(number);
            Err(PeerError::Quic(error.to_string()))
        }
    }
}

#[cfg(test)]
#[path = "quiche_peers_test.rs"]
mod tests;
