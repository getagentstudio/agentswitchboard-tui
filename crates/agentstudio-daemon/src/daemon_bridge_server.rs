//! Starting the daemon (M2): its ML-DSA-65 identity on stock tokio-quiche,
//! the ticket authority it checks every read against, and the Router bridge
//! behind the link.
//!
//! The authority (Central's key set and the fences its feed pushes) is given
//! to the daemon. How the feed reaches an installed daemon is not designed in
//! gw/DEL-02: the `agentstudio-daemon` binary reads it from its config file
//! and again on `SIGHUP`, a staged stand-in (`daemon_cli_config`).

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};

use agentstudio_link_quiche::{
    DaemonAuthority, DaemonHandle, LinkClock, MlDsa65DaemonIdentity, NegativeControls, PeerError,
    ScriptedSource, WindowProfile, quiche_peers::start_bound_daemon,
};

use crate::router_http_client::RouterHttpClient;
use crate::router_read_bridge::{BridgeCounters, RouterReadBridge};
use crate::session_workspace_directory::SessionWorkspaceDirectory;

/// What a daemon is started with.
pub struct DaemonBridgeConfig {
    /// Where the daemon listens for the gateway.
    pub bind: SocketAddr,
    /// The Router's `/mcp/session` listener on this Mac.
    pub router: SocketAddr,
    /// This Mac's machine id, as the Router's read addresses name it.
    pub machine_id: String,
    pub authority: DaemonAuthority,
    /// The identity generation the daemon's certificate carries.
    pub serving_generation: u64,
    pub directory: Arc<dyn SessionWorkspaceDirectory>,
    pub clock: Arc<dyn LinkClock>,
    pub profile: WindowProfile,
    /// Wrong-build switches for negative controls; `none()` in a product.
    pub controls: NegativeControls,
}

/// A running daemon.
pub struct DaemonBridgeServer {
    server: agentstudio_link_quiche::DaemonServer,
    pub address: SocketAddr,
    pub handle: DaemonHandle,
    pub counters: Arc<BridgeCounters>,
}

impl DaemonBridgeServer {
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
        Self::start_bound(config, identity, socket, router)
    }

    /// The lease, authority feed and workspace projection belong to the same
    /// serving interval. Losing the lease invalidates the generation before shutdown.
    pub async fn serve_registered(
        mut config: DaemonBridgeConfig,
        identity: &MlDsa65DaemonIdentity,
        registration: crate::broker_peer_registration::DaemonPeerRegistrationClient,
        stop: impl Future<Output = ()>,
    ) -> Result<(), PeerError> {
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
        config.serving_generation = lease.serving_generation();
        config.clock = authority.clock().clone();
        let bindings = Arc::new(RouterWorkspaceBindingClient::default());
        config.directory = bindings.clone();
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
        let server = Self::start_bound(config, identity, socket, router)?;
        let outcome = tokio::select! {
            biased;
            () = stop => Ok(()),
            loss = lease.wait_for_loss() => loss,
            () = client.run() => Err(std::io::ErrorKind::ConnectionAborted.into()),
            () = bindings.run(&endpoint,machine_id,authority.clock().as_ref()) => Err(std::io::ErrorKind::ConnectionAborted.into()),
        };
        server.shutdown().await;
        outcome.map_err(PeerError::Io)
    }

    fn start_bound(
        config: DaemonBridgeConfig,
        identity: &MlDsa65DaemonIdentity,
        socket: tokio::net::UdpSocket,
        router: RouterHttpClient,
    ) -> Result<Self, PeerError> {
        let slot = Arc::new(OnceLock::new());
        let bridge = RouterReadBridge::new(
            tokio::runtime::Handle::current(),
            router,
            config.machine_id,
            config.directory,
            slot.clone(),
        );
        let counters = bridge.counters();
        let source: Arc<Mutex<dyn ScriptedSource>> = Arc::new(Mutex::new(bridge));
        let handle = DaemonHandle::new_with_authority(
            source,
            config.controls,
            config.authority,
            config.serving_generation,
        );
        // The bridge answers through the daemon it is the source of.
        let _ = slot.set(handle.clone());
        let server = start_bound_daemon(
            socket,
            config.profile,
            handle.clone(),
            identity,
            config.clock,
        )?;
        Ok(Self {
            address: server.local_addr,
            server,
            handle,
            counters,
        })
    }
}
