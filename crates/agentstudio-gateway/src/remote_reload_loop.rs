use crate::{
    desktop_lifecycle::{ConfigSource, LifecycleEvent, LifecycleSignal},
    desktop_link_dialer::QuichePeerDirectoryAdapter,
    remote::{
        central_person_link::CentralPersonLinkClient,
        gateway_reconnect_plan::{PeerReloadAction, PeerReloadRefusal, evaluate_peer_reload},
        person_link_settings::{PersonLinkUrl, PersonUpgradeCredentialProvider},
        remote_cli_config::{
            GatewayLinkMode, GatewayTicketSource, RemoteLinkConfigError, RouterBrokerGatewayConfig,
        },
    },
    remote_broker_launch::{BrokerReloadRefusal, OwnedTask, evaluate_broker_reload},
};
use agentstudio_gateway_core::ports::peer_directory::PeerDirectoryPort;
use agentstudio_link_core::{FeedApplyRefusal, PeerIdentityRecord};
use agentstudio_link_quiche::{GatewayCommand, GatewayHandle};
use agentstudio_link_wire::WorkspaceTicketBytes;
use std::{error::Error, path::PathBuf, sync::Arc};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
// A JSON type error can quote the offending value, including a credential.
pub(crate) fn config_refusal(error: RemoteLinkConfigError) -> String {
    match error {
        RemoteLinkConfigError::Malformed(_) => {
            "the config is not the gateway's remote-link config".to_owned()
        }
        other => other.to_string(),
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ReloadRefusal {
    #[error("{0}")]
    Broker(#[from] BrokerReloadRefusal),
    #[error("gateway-reload-refused reason=the peer source changed")]
    PeerSource,
    #[error("gateway-ticket-refresh-refused reason=the central link target changed")]
    CentralTarget,
    #[error("gateway-ticket-refresh-refused reason=the ticket source changed")]
    TicketSource,
    #[error("gateway-reload-refused reason={0}")]
    Peer(#[from] PeerReloadRefusal),
    #[error("gateway-reload-refused reason=the peer record was refused ({0})")]
    Directory(#[from] FeedApplyRefusal),
}

pub(crate) enum ActivePeer {
    Static(Box<LivePeer>),
    Broker {
        broker: RouterBrokerGatewayConfig,
        _feed: OwnedTask,
    },
}

pub(crate) struct LivePeer {
    pub(crate) initial: PeerIdentityRecord,
    pub(crate) current: PeerIdentityRecord,
    pub(crate) cursor: u64,
    pub(crate) directory: QuichePeerDirectoryAdapter,
}

impl LivePeer {
    fn reload(
        &mut self,
        next: PeerIdentityRecord,
        wake: &watch::Sender<u64>,
    ) -> Result<(), ReloadRefusal> {
        let action = evaluate_peer_reload(&self.initial, &self.current, &next, self.cursor)?;
        let event = match action {
            PeerReloadAction::Unchanged => return Ok(()),
            PeerReloadAction::Delta(event) | PeerReloadAction::Snapshot(event) => event,
        };
        self.directory.apply(event)?;
        self.cursor = self.cursor.saturating_add(1);
        self.current = next;
        eprintln!(
            "gateway-peer-reloaded generation={}",
            self.current.generation
        );
        wake.send_modify(|n| *n = n.wrapping_add(1));
        Ok(())
    }
}

// The file watch lives from startup. Central's reader becomes a pair of refresh tasks
// once the initial ticket has been accepted.
pub(crate) enum TicketMode<Central> {
    Central(Central),
    ConfigFile(watch::Sender<WorkspaceTicketBytes>),
}

pub(crate) type PendingProvider = std::sync::Mutex<
    Option<
        Box<
            dyn PersonUpgradeCredentialProvider<crate::remote::person_link_settings::PersonLinkUrl>,
        >,
    >,
>;
pub(crate) struct CentralRefresh {
    pub(crate) url: PersonLinkUrl,
    pub(crate) workspace_ids: Option<Vec<workspace_ids::WorkspaceId>>,
    pub(crate) updates: watch::Sender<PendingProvider>,
    pub(crate) _reloader: OwnedTask,
    pub(crate) _refreshing: OwnedTask,
}

pub(crate) fn static_reload_target(
    next: GatewayLinkMode,
) -> Result<(PeerIdentityRecord, GatewayTicketSource), ReloadRefusal> {
    match next {
        GatewayLinkMode::Static {
            peer,
            ticket_source,
        } => Ok((peer, ticket_source)),
        GatewayLinkMode::RouterBroker { .. } => Err(ReloadRefusal::PeerSource),
    }
}

impl TicketMode<CentralRefresh> {
    fn reload(
        &self,
        next_mode: GatewayLinkMode,
        live_peer: &mut ActivePeer,
        gateway: &GatewayHandle,
        wake: &watch::Sender<u64>,
    ) -> Result<(), ReloadRefusal> {
        let live_peer = match live_peer {
            ActivePeer::Static(live) => live,
            ActivePeer::Broker { broker, .. } => {
                let Self::Central(refresh) = self else {
                    return Err(ReloadRefusal::TicketSource);
                };
                evaluate_broker_reload(broker, &refresh.url, &refresh.workspace_ids, &next_mode)?;
                eprintln!("gateway-reloaded unchanged");
                return Ok(());
            }
        };
        let (peer, source) = static_reload_target(next_mode)?;
        match (self, source) {
            (Self::Central(refresh), GatewayTicketSource::CentralPersonLink { settings, .. }) => {
                if settings.url != refresh.url {
                    return Err(ReloadRefusal::CentralTarget);
                }
                live_peer.reload(peer, wake)?;
                refresh
                    .updates
                    .send_replace(std::sync::Mutex::new(Some(settings.provider)));
                eprintln!("gateway-central-bearer-reload-queued");
            }
            (Self::ConfigFile(tx), GatewayTicketSource::ConfigFile(ticket)) => {
                live_peer.reload(peer, wake)?;
                let _ = tx.send(ticket.clone());
                // Printed before the send, so the daemon's answer never precedes it.
                eprintln!("gateway-ticket-refresh-sent");
                gateway.send(GatewayCommand::RefreshWorkspaceTicket(ticket));
                wake.send_modify(|n| *n = n.wrapping_add(1));
            }
            _ => return Err(ReloadRefusal::TicketSource),
        }
        Ok(())
    }
}

pub(crate) struct RunningGateway {
    pub socket: PathBuf,
    pub machine_id: workspace_capability_ticket::MachineId,
    pub peer_auth: crate::peer_auth::GatewayPeerAuth,
    pub endpoint: agentstudio_gateway_contract::session_contract::EndpointRef,
    pub routes: crate::session::gateway_scope::SessionRoutes,
    pub refresh: TicketMode<CentralRefresh>,
    pub live_peer: ActivePeer,
    pub gateway: GatewayHandle,
    pub reconnect_wake: watch::Sender<u64>,
}
impl RunningGateway {
    pub async fn run_reload_loop<S: crate::session::session_source::SessionSource + 'static>(
        self,
        server: crate::unix_http::unix_gateway_server::GatewayServer<S>,
        config: impl ConfigSource,
        mut signals: impl LifecycleSignal,
    ) -> Result<(), Box<dyn Error>> {
        let Self {
            socket,
            machine_id,
            peer_auth,
            endpoint,
            routes,
            refresh,
            mut live_peer,
            gateway,
            reconnect_wake,
        } = self;
        let stop = CancellationToken::new();
        let serving = server.serve(stop.clone());
        tokio::pin!(serving);
        loop {
            tokio::select! {
                result = &mut serving => return result.map_err(Into::into),
                event = signals.next() => {
                    if matches!(event, LifecycleEvent::Stop) { break; }
                    let next = match config.read() {
                        Ok(next) => next,
                        Err(error) => {
                            eprintln!("gateway-ticket-refresh-refused reason={}", config_refusal(error));
                            continue;
                        }
                    };
                    if next.socket != socket {
                        eprintln!("gateway-reload-refused reason=the gateway socket changed");
                        continue;
                    }
                    if next.machine_id != machine_id {
                        eprintln!("gateway-reload-refused reason=the machine id changed");
                        continue;
                    }
                    if next.peer_auth != peer_auth {
                        eprintln!("gateway-reload-refused reason=the peer policy changed");
                        continue;
                    }
                    if next.endpoint != endpoint || next.routes != routes {
                        eprintln!("gateway-reload-refused reason=the endpoint changed");
                        continue;
                    }
                    if let Err(refusal) = refresh.reload(
                        next.mode, &mut live_peer, &gateway, &reconnect_wake,
                    ) {
                        eprintln!("{refusal}");
                    }
                },
            }
        }
        stop.cancel();
        serving.await?;
        Ok(())
    }
}
/// Only this task waits for an in-flight call to release the Person-Link socket.
/// Newer requests replace pending ones while the gateway keeps serving.
pub(crate) async fn run_central_bearer_reloader(
    client: Arc<CentralPersonLinkClient>,
    mut updates: watch::Receiver<PendingProvider>,
    refresh_now: mpsc::Sender<()>,
    reconnect_wake: watch::Sender<u64>,
) {
    while updates.changed().await.is_ok() {
        let next = updates
            .borrow_and_update()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(provider) = next {
            if client.update_provider(provider).await {
                eprintln!("gateway-central-bearer-reloaded");
            }
            let _ = refresh_now.try_send(());
            reconnect_wake.send_modify(|n| *n = n.wrapping_add(1));
        }
    }
}
