//! Bind a broker mint and the directory subscription to the same launch target.
use crate::remote::{
    broker_credential_provider::SignedRouterBrokerProvider,
    broker_peer_directory_feed::{BrokerPeerDirectoryFeed, wait_for_initial_peer},
    person_link_settings::{PersonLinkSettings, PersonLinkUrl},
    remote_cli_config::{GatewayLinkMode, RouterBrokerGatewayConfig},
};
use agentstudio_link_quiche::{LinkClock, PeerDirectory};
use agentstudio_router_broker::peer_transport::{
    BrokerEndpoint, BrokerSocketPaths, LocalPeerAuthenticator,
};
use std::{io, sync::Arc};
use workspace_capability_ticket::MachineId;

/// A spawned task, stopped when the gateway ends.
pub(crate) struct OwnedTask(pub(crate) tokio::task::JoinHandle<()>);

impl Drop for OwnedTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum BrokerReloadRefusal {
    #[error("gateway-reload-refused reason=the broker target changed")]
    BrokerTarget,
    #[error("gateway-ticket-refresh-refused reason=the central link target changed")]
    CentralTarget,
    #[error("gateway-reload-refused reason=the broker workspace scope changed")]
    WorkspaceScope,
    #[error("gateway-reload-refused reason=the peer source changed")]
    PeerSource,
}

pub(crate) fn evaluate_broker_reload(
    current_broker: &RouterBrokerGatewayConfig,
    current_url: &PersonLinkUrl,
    current_workspace_ids: &Option<Vec<workspace_ids::WorkspaceId>>,
    next: &GatewayLinkMode,
) -> Result<(), BrokerReloadRefusal> {
    let GatewayLinkMode::RouterBroker {
        broker,
        url,
        workspace_ids,
    } = next
    else {
        return Err(BrokerReloadRefusal::PeerSource);
    };
    if broker != current_broker {
        return Err(BrokerReloadRefusal::BrokerTarget);
    }
    if url != current_url {
        return Err(BrokerReloadRefusal::CentralTarget);
    }
    if workspace_ids != current_workspace_ids {
        return Err(BrokerReloadRefusal::WorkspaceScope);
    }
    Ok(())
}

/// The Router's sockets on this Mac. Only a debug build can be sent to another Router's.
pub(crate) fn router_socket_paths(
    #[cfg(debug_assertions)] router_root: Option<&std::path::Path>,
) -> io::Result<BrokerSocketPaths> {
    #[cfg(debug_assertions)]
    if let Some(root) = router_root {
        return agentstudio_router_broker::peer_transport::broker_socket_paths_for_router_root(
            root,
        );
    }
    agentstudio_router_broker::broker_socket_paths()
}

pub(super) struct BrokerLaunch {
    endpoint: BrokerEndpoint,
    machine: MachineId,
    clock: Arc<dyn LinkClock>,
}

impl BrokerLaunch {
    pub(super) fn prepare(
        broker: &RouterBrokerGatewayConfig,
        url: PersonLinkUrl,
        machine: MachineId,
        clock: Arc<dyn LinkClock>,
        authenticator: Arc<dyn LocalPeerAuthenticator>,
    ) -> io::Result<(Self, PersonLinkSettings)> {
        let paths = router_socket_paths(
            #[cfg(debug_assertions)]
            broker.router_root.as_deref(),
        )?;
        let provider = SignedRouterBrokerProvider {
            endpoint: BrokerEndpoint {
                path: paths.mint,
                authenticator: authenticator.clone(),
            },
            person_id: broker.person_id,
            target_machine_id: uuid::Uuid::from_bytes(*machine.as_bytes()),
            clock: clock.clone(),
        };
        let launch = Self {
            endpoint: BrokerEndpoint {
                path: paths.broker,
                authenticator,
            },
            machine,
            clock,
        };
        Ok((
            launch,
            PersonLinkSettings {
                url,
                provider: Box::new(provider),
            },
        ))
    }

    pub(super) async fn subscribe(
        self,
        directory: &PeerDirectory,
    ) -> Result<OwnedTask, &'static str> {
        let feed = BrokerPeerDirectoryFeed::new(
            self.endpoint,
            uuid::Uuid::from_bytes(*self.machine.as_bytes()),
            self.clock.clone(),
            directory.clone(),
        );
        let task = OwnedTask(tokio::spawn(feed.run()));
        wait_for_initial_peer(directory, self.machine, self.clock.as_ref()).await?;
        Ok(task)
    }
}

#[cfg(test)]
#[path = "remote_broker_launch_test.rs"]
mod tests;
