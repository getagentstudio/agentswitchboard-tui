//! Starting the two ends on stock tokio-quiche: the daemon listens, the
//! gateway dials. Each accepted or dialled connection gets its own
//! `LinkQuicApp`; the gateway's machines live in one shared `GatewayLink`
//! across connections.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use agentstudio_link_wire::ConnectionNumber;
use futures_util::StreamExt;
use tokio::net::UdpSocket;
use tokio::sync::watch;
use tokio_quiche::metrics::DefaultMetrics;
use tokio_quiche::quic::connect_with_config;
use tokio_quiche::settings::{CertificateKind, Hooks, TlsCertificatePaths};
use tokio_quiche::socket::Socket;
use tokio_quiche::{ConnectionParams, QuicResult, listen};

use crate::daemon_link::{
    DaemonCommand, DaemonLink, DaemonStats, PAGE_RECORDS_KEPT, ScriptedSource,
};
use crate::gateway_link::{GatewayLink, GatewayStats};
use crate::link_clock::LinkClock;
use crate::link_transport::LinkTransport;
use crate::negative_controls::NegativeControls;
use crate::output_queue::GatewayOutputs;
use crate::quiche_app::{LinkQuicApp, LinkSide};
use crate::shim_messages::GatewayCommand;
use crate::transport_settings::{EffectiveQuicheConfigReceipt, WindowProfile, link_quic_settings};

fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, thiserror::Error)]
pub enum PeerError {
    #[error("TLS identity: {0}")]
    Identity(String),
    #[error("socket: {0}")]
    Io(#[from] std::io::Error),
    #[error("QUIC: {0}")]
    Quic(String),
    #[error("the gateway may not dial now (the old connection is not closed)")]
    DialRefused,
}

/// A self-signed identity for the daemon, written where the caller says.
/// M3 does not verify the far end's key (introduction is gw/DEL-08).
pub struct TlsIdentityFiles {
    pub certificate: PathBuf,
    pub private_key: PathBuf,
}

pub fn write_tls_identity(directory: &Path) -> Result<TlsIdentityFiles, PeerError> {
    let identity = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()])
        .map_err(|error| PeerError::Identity(error.to_string()))?;
    let certificate = directory.join("link-daemon.crt");
    let private_key = directory.join("link-daemon.key");
    std::fs::write(&certificate, identity.cert.pem())?;
    std::fs::write(&private_key, identity.signing_key.serialize_pem())?;
    Ok(TlsIdentityFiles {
        certificate,
        private_key,
    })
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
            },
            self.wake.subscribe(),
        )
    }

    pub fn dial(&self) -> Option<ConnectionNumber> {
        lock(&self.link).dial()
    }

    pub fn dial_failed(&self, number: ConnectionNumber) {
        lock(&self.link).dial_failed(number);
    }
}

/// The gateway side of one connection.
pub struct GatewaySide {
    link: Arc<Mutex<GatewayLink>>,
    number: ConnectionNumber,
}

impl LinkSide for GatewaySide {
    fn on_established(&mut self, transport: &mut dyn LinkTransport) {
        lock(&self.link).established(self.number, transport);
    }

    fn on_packets(&mut self, transport: &mut dyn LinkTransport) {
        lock(&self.link).read(self.number, transport, true);
    }

    fn on_turn(&mut self, transport: &mut dyn LinkTransport, local_wake: bool) {
        lock(&self.link).turn(self.number, transport, local_wake);
    }

    fn on_closed(&mut self) {
        lock(&self.link).lost(self.number);
    }

    fn next_wake_at(&self) -> Option<agentstudio_link_core::LinkInstant> {
        lock(&self.link).next_deadline()
    }

    fn wanted(&self) -> bool {
        !lock(&self.link).is_retired(self.number)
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
}

impl DaemonHandle {
    pub fn new(source: Arc<Mutex<dyn ScriptedSource>>, controls: NegativeControls) -> Self {
        let (wake, _) = watch::channel(0);
        Self {
            queues: Arc::new(Mutex::new(Vec::new())),
            stats: Arc::new(Mutex::new(DaemonStats::default())),
            wake: Arc::new(wake),
            controls,
            source,
        }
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
        (
            DaemonSide {
                link: DaemonLink::new(self.controls),
                handle: self.clone(),
                commands,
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
}

impl DaemonSide {
    fn publish_stats(&self) {
        let mut stats = lock(&self.handle.stats);
        let current = self.link.stats();
        stats.tracked_bytes = current.tracked_bytes;
        stats.peak_tracked_bytes = stats.peak_tracked_bytes.max(current.peak_tracked_bytes);
        stats.refused_versions = stats.refused_versions.max(current.refused_versions);
        stats.refused_commands = stats.refused_commands.max(current.refused_commands);
        stats.stale_frames_dropped = stats.stale_frames_dropped.max(current.stale_frames_dropped);
        stats.follows_cut_off = stats.follows_cut_off.max(current.follows_cut_off);
        stats.follows_opened = stats.follows_opened.max(current.follows_opened);
        stats.live_events_taken = stats.live_events_taken.max(current.live_events_taken);
        stats.largest_history_write = stats
            .largest_history_write
            .max(current.largest_history_write);
        stats.history_bytes_offered = stats
            .history_bytes_offered
            .max(current.history_bytes_offered);
        // Each connection's side counts its own pages: the handle keeps the
        // largest count per request and every finish any side made.
        for (request, accepted) in &current.history_bytes_accepted {
            let kept = stats.history_bytes_accepted.entry(*request).or_insert(0);
            *kept = (*kept).max(*accepted);
        }
        for finish in &current.page_finishes {
            if !stats.page_finishes.contains(finish) {
                stats.page_finishes.push(*finish);
            }
        }
        while stats.history_bytes_accepted.len() > PAGE_RECORDS_KEPT {
            stats.history_bytes_accepted.pop_first();
        }
        let excess = stats.page_finishes.len().saturating_sub(PAGE_RECORDS_KEPT);
        stats.page_finishes.drain(..excess);
        stats.offered_order = current.offered_order.clone();
        stats.history_writes_unrecorded = current.history_writes_unrecorded;
        // What the side publishing now holds, not a high-water mark.
        stats.streams_held = current.streams_held;
        stats.page_sessions_held = current.page_sessions_held;
        if current.applied_switch.is_some() {
            stats.applied_switch = current.applied_switch;
        }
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

    fn on_closed(&mut self) {}

    fn next_wake_at(&self) -> Option<agentstudio_link_core::LinkInstant> {
        None
    }
}

/// A running daemon listener.
pub struct DaemonServer {
    pub local_addr: SocketAddr,
    pub receipt: EffectiveQuicheConfigReceipt,
}

/// Binds the daemon on `bind` and serves every connection that arrives, each
/// binding timing its own schedule on `clock`.
pub async fn start_daemon(
    bind: SocketAddr,
    profile: WindowProfile,
    handle: DaemonHandle,
    identity: &TlsIdentityFiles,
    clock: Arc<dyn LinkClock>,
) -> Result<DaemonServer, PeerError> {
    let socket = UdpSocket::bind(bind).await?;
    let local_addr = socket.local_addr()?;
    let settings = link_quic_settings(profile);
    let receipt = EffectiveQuicheConfigReceipt::read(profile, &settings);
    let certificate = identity.certificate.to_string_lossy().into_owned();
    let private_key = identity.private_key.to_string_lossy().into_owned();
    let params = ConnectionParams::new_server(
        settings,
        TlsCertificatePaths {
            cert: &certificate,
            private_key: &private_key,
            kind: CertificateKind::X509,
        },
        Hooks::default(),
    );
    let mut streams = listen([socket], params, DefaultMetrics)?;
    let mut accepted = streams
        .pop()
        .ok_or_else(|| PeerError::Quic("no listener stream".to_owned()))?;
    tokio::spawn(async move {
        while let Some(connection) = accepted.next().await {
            let Ok(connection) = connection else {
                continue;
            };
            let (side, wake) = handle.side();
            let _running = connection.start(LinkQuicApp::new(side, wake, clock.clone()));
        }
    });
    Ok(DaemonServer {
        local_addr,
        receipt,
    })
}

/// Dials the daemon at `daemon` for the gateway's next connection.
pub async fn connect_gateway(
    handle: &GatewayHandle,
    daemon: SocketAddr,
    profile: WindowProfile,
) -> Result<(ConnectionNumber, EffectiveQuicheConfigReceipt), PeerError> {
    let number = handle.dial().ok_or(PeerError::DialRefused)?;
    let settings = link_quic_settings(profile);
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
        let params = ConnectionParams::new_client(settings, None, Hooks::default());
        let (side, wake) = handle.side_for(number);
        connect_with_config(
            socket,
            Some("localhost"),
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
