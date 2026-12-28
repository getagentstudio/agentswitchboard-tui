//! Starting the daemon (M2): its ML-DSA-65 identity on stock tokio-quiche,
//! the ticket authority it checks every read against, and the Router bridge
//! behind the link.
//!
//! A registered listener gets its generation, workspace bindings and authority
//! from the same Router lease. Direct listeners take their inputs at startup.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};

use agentstudio_link_quiche::{
    DaemonAuthority, DaemonHandle, EffectiveQuicheConfigReceipt, LinkClock, MlDsa65DaemonIdentity,
    NegativeControls, PeerError, ScriptedSource, WindowProfile, quiche_peers::start_bound_daemon,
};
use tokio::sync::watch;

use crate::daemon_telemetry::{format_daemon_stats_line, format_quic_config_line};
use crate::router_http_client::RouterHttpClient;
use crate::router_read_bridge::{BridgeCounters, RouterReadBridge};
use crate::session_workspace_directory::SessionWorkspaceDirectory;
use crate::status_output::write_status_line;

/// What a daemon is started with.
pub struct DaemonBridgeConfig {
    /// Where the daemon listens for the gateway.
    pub bind: SocketAddr,
    /// The Router's `/mcp/session` listener on this Mac.
    pub router: SocketAddr,
    /// This Mac's machine id, as the Router's read addresses name it.
    pub machine_id: String,
    pub authority: DaemonAuthority,
    /// The generation used for ticket admission.
    pub serving_generation: u64,
    pub directory: Arc<dyn SessionWorkspaceDirectory>,
    pub clock: Arc<dyn LinkClock>,
    pub profile: WindowProfile,
    /// Wrong-build switches for negative controls; `none()` in a product.
    pub controls: NegativeControls,
}

/// A registered daemon has no TCP Router address, static directory or file generation.
pub struct RegisteredDaemonConfig {
    pub bind: SocketAddr,
    pub machine_id: String,
    pub authority: DaemonAuthority,
    pub profile: WindowProfile,
    pub controls: NegativeControls,
}

impl From<DaemonBridgeConfig> for RegisteredDaemonConfig {
    fn from(config: DaemonBridgeConfig) -> Self {
        Self {
            bind: config.bind,
            machine_id: config.machine_id,
            authority: config.authority,
            profile: config.profile,
            controls: config.controls,
        }
    }
}

/// A running daemon.
pub struct DaemonBridgeServer {
    server: agentstudio_link_quiche::DaemonServer,
    pub address: SocketAddr,
    pub handle: DaemonHandle,
    pub counters: Arc<BridgeCounters>,
}

impl DaemonBridgeServer {
    pub fn receipt(&self) -> &EffectiveQuicheConfigReceipt {
        &self.server.receipt
    }

    pub fn stats_line(&self) -> String {
        format_daemon_stats_line(&self.handle.stats(), self.receipt())
    }

    pub async fn shutdown(self) {
        self.server.shutdown().await;
    }

    /// Starts the daemon under `identity` with `config`.
    pub async fn start(
        config: DaemonBridgeConfig,
        identity: &MlDsa65DaemonIdentity,
    ) -> Result<Self, PeerError> {
        let socket = tokio::net::UdpSocket::bind(config.bind).await?;
        let router = RouterHttpClient::new(config.router);
        Self::start_bound(
            RegisteredDaemonConfig {
                bind: config.bind,
                machine_id: config.machine_id,
                authority: config.authority,
                profile: config.profile,
                controls: config.controls,
            },
            identity,
            socket,
            router,
            config.directory,
            config.serving_generation,
            config.clock,
        )
    }

    /// The lease, authority feed and workspace projection belong to the same
    /// serving interval. Losing the lease invalidates the generation before shutdown.
    pub async fn serve_registered(
        config: DaemonBridgeConfig,
        identity: &MlDsa65DaemonIdentity,
        registration: crate::broker_peer_registration::DaemonPeerRegistrationClient,
        stop: impl Future<Output = ()>,
    ) -> Result<(), PeerError> {
        Self::serve_registered_with_ready(config, identity, registration, stop, |_| {}).await
    }

    /// Announce the bound address only after registration and listener startup succeed.
    pub async fn serve_registered_with_ready(
        config: impl Into<RegisteredDaemonConfig>,
        identity: &MlDsa65DaemonIdentity,
        registration: crate::broker_peer_registration::DaemonPeerRegistrationClient,
        stop: impl Future<Output = ()>,
        on_ready: impl FnOnce(SocketAddr),
    ) -> Result<(), PeerError> {
        let (_unused, stats_dump) = watch::channel(0);
        Self::serve_registered_with_telemetry(
            config,
            identity,
            registration,
            stop,
            stats_dump,
            write_status_line,
            on_ready,
        )
        .await
    }

    /// Also reports the counters through `report`: whenever `stats_dump` changes, and once after serving.
    pub async fn serve_registered_with_telemetry(
        config: impl Into<RegisteredDaemonConfig>,
        identity: &MlDsa65DaemonIdentity,
        registration: crate::broker_peer_registration::DaemonPeerRegistrationClient,
        stop: impl Future<Output = ()>,
        mut stats_dump: watch::Receiver<u64>,
        report: impl Fn(std::fmt::Arguments<'_>),
        on_ready: impl FnOnce(SocketAddr),
    ) -> Result<(), PeerError> {
        let config = config.into();
        use crate::{
            broker_authority_client::DaemonMachineLinkAuthorityClient,
            router_http_client::RouterTransport,
            router_workspace_binding::RouterWorkspaceBindingClient,
        };
        if !config.bind.ip().is_loopback()
            || config.machine_id != registration.machine_id.to_string()
        {
            return Err(PeerError::Identity(
                "broker registration target mismatch".into(),
            ));
        }
        let socket = tokio::net::UdpSocket::bind(config.bind).await?;
        let authority = config.authority.clone();
        crate::central_authority_feed::fail_closed(&authority);
        let lease = registration
            .register(identity, socket.local_addr()?, &authority)
            .await?;
        let bindings = Arc::new(RouterWorkspaceBindingClient::default());
        let machine_id = registration.machine_id;
        let endpoint = registration.endpoint;
        let router = RouterHttpClient::with_transport(RouterTransport::UnixSocket {
            path: endpoint.path.with_file_name("mcp-session.sock"),
            authenticator: endpoint.authenticator.clone(),
        });
        let client = DaemonMachineLinkAuthorityClient {
            machine_id,
            endpoint: endpoint.clone(),
            authority: authority.clone(),
        };
        let server = Self::start_bound(
            config,
            identity,
            socket,
            router,
            bindings.clone(),
            lease.serving_generation(),
            authority.clock().clone(),
        )?;
        report(format_args!(
            "{}",
            format_quic_config_line(server.receipt())
        ));
        on_ready(server.address);
        // A dump must never cancel or restart the lease and feed futures.
        let report_stats = async {
            while stats_dump.changed().await.is_ok() {
                report(format_args!("{}", server.stats_line()));
            }
            std::future::pending::<()>().await;
        };
        let outcome = tokio::select! {
            biased;
            () = stop => Ok(()),
            loss = lease.wait_for_loss() => loss,
            () = client.run() => Err(std::io::ErrorKind::ConnectionAborted.into()),
            () = bindings.run(&endpoint,machine_id,authority.clock().as_ref()) => Err(std::io::ErrorKind::ConnectionAborted.into()),
            () = report_stats => Ok(()),
        };
        report(format_args!("{}", server.stats_line()));
        server.shutdown().await;
        outcome.map_err(PeerError::Io)
    }

    fn start_bound(
        config: RegisteredDaemonConfig,
        identity: &MlDsa65DaemonIdentity,
        socket: tokio::net::UdpSocket,
        router: RouterHttpClient,
        directory: Arc<dyn SessionWorkspaceDirectory>,
        serving_generation: u64,
        clock: Arc<dyn LinkClock>,
    ) -> Result<Self, PeerError> {
        let slot = Arc::new(OnceLock::new());
        let bridge = RouterReadBridge::new(
            tokio::runtime::Handle::current(),
            router,
            config.machine_id,
            directory,
            slot.clone(),
            clock.clone(),
        );
        let counters = bridge.counters();
        let source: Arc<Mutex<dyn ScriptedSource>> = Arc::new(Mutex::new(bridge));
        let handle = DaemonHandle::new_with_authority(
            source,
            config.controls,
            config.authority,
            serving_generation,
        );
        // The bridge answers through the daemon it is the source of.
        let _ = slot.set(handle.clone());
        let server = start_bound_daemon(socket, config.profile, handle.clone(), identity, clock)?;
        Ok(Self {
            address: server.local_addr,
            server,
            handle,
            counters,
        })
    }
}
