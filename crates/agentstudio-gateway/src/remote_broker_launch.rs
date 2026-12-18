//! Bind a broker mint and the directory subscription to the same launch target.
use crate::remote::{
    broker_credential_provider::SignedRouterBrokerProvider,
    broker_peer_directory_feed::{BrokerPeerDirectoryFeed, wait_for_initial_peer},
    person_link_settings::{PersonLinkSettings, PersonLinkUrl},
    remote_cli_config::RouterBrokerGatewayConfig,
};
use agentstudio_link_quiche::{LinkClock, PeerDirectory};
use agentstudio_router_broker::peer_transport::{
    BrokerEndpoint, BrokerSocketPaths, MacOsPeerAuthenticator,
};
use std::{io, sync::Arc};
use workspace_capability_ticket::MachineId;

fn socket_paths(_broker: &RouterBrokerGatewayConfig) -> io::Result<BrokerSocketPaths> {
    #[cfg(debug_assertions)]
    if let Some(root) = &_broker.router_root {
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
    ) -> io::Result<(Self, PersonLinkSettings)> {
        let paths = socket_paths(broker)?;
        let authenticator = Arc::new(MacOsPeerAuthenticator::for_local_client());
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
    ) -> Result<super::OwnedTask, &'static str> {
        let feed = BrokerPeerDirectoryFeed::new(
            self.endpoint,
            uuid::Uuid::from_bytes(*self.machine.as_bytes()),
            self.clock.clone(),
            directory.clone(),
        );
        let task = super::OwnedTask(tokio::spawn(feed.run()));
        wait_for_initial_peer(directory, self.machine, self.clock.as_ref()).await?;
        Ok(task)
    }
}
