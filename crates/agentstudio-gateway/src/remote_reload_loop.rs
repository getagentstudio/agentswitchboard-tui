use crate::{
    desktop_lifecycle::{ConfigSource, LaunchReadError, LifecycleEvent, LifecycleSignal},
    desktop_link_dialer::QuichePeerDirectoryAdapter,
    gateway_telemetry::format_gateway_stats_line,
    remote::{
        central_person_link::CentralPersonLinkClient,
        gateway_reconnect_plan::{PeerReloadAction, PeerReloadRefusal, evaluate_peer_reload},
        login_pause::LoginPauseCoordinator,
        machine_link_tasks::OwnedTask,
        person_link_settings::{PersonLinkUrl, PersonUpgradeCredentialProvider},
        remote_cli_config::{
            GatewayLinkMode, GatewayTicketSource, RemoteLinkConfigError, RemoteLinkLaunch,
            RouterBrokerGatewayConfig,
        },
    },
    remote_broker_launch::{BrokerReloadRefusal, evaluate_broker_reload},
};
use agentstudio_gateway_core::ports::{
    diagnostic_sink::{DiagnosticSink, GatewayDiagnostic},
    peer_directory::PeerDirectoryPort,
};
use agentstudio_link_core::{FeedApplyRefusal, PeerIdentityRecord};
use agentstudio_link_quiche::{GatewayCommand, GatewayHandle};
use agentstudio_link_wire::WorkspaceTicketBytes;
use std::{error::Error, path::PathBuf, sync::Arc};
use tokio::sync::watch;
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

fn unread_launch(error: LaunchReadError) -> String {
    match error {
        LaunchReadError::Config(error) => format!(
            "gateway-ticket-refresh-refused reason={}",
            config_refusal(error)
        ),
        LaunchReadError::Enrollment(error) => format!("gateway-reload-refused reason={error}"),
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
        _login_watch: OwnedTask,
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
        login_pause: &LoginPauseCoordinator,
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
        login_pause.wake_now();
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
    pub(crate) fn reload(
        &self,
        next_mode: GatewayLinkMode,
        live_peer: &mut ActivePeer,
        gateway: &GatewayHandle,
        login_pause: &LoginPauseCoordinator,
    ) -> Result<(), ReloadRefusal> {
        let live_peer = match live_peer {
            ActivePeer::Static(live) => live,
            ActivePeer::Broker { broker, .. } => {
                let Self::Central(refresh) = self else {
                    return Err(ReloadRefusal::TicketSource);
                };
                evaluate_broker_reload(broker, &refresh.url, &refresh.workspace_ids, &next_mode)?;
                // One coalesced wake resumes a LoginPaused gateway without double-firing.
                login_pause.wake_now();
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
                live_peer.reload(peer, login_pause)?;
                refresh
                    .updates
                    .send_replace(std::sync::Mutex::new(Some(settings.provider)));
                eprintln!("gateway-central-bearer-reload-queued");
            }
            (Self::ConfigFile(tx), GatewayTicketSource::ConfigFile(ticket)) => {
                live_peer.reload(peer, login_pause)?;
                let _ = tx.send(ticket.clone());
                // Printed before the send, so the daemon's answer never precedes it.
                eprintln!("gateway-ticket-refresh-sent");
                gateway.send(GatewayCommand::RefreshWorkspaceTicket(ticket));
                login_pause.wake_now();
            }
            _ => return Err(ReloadRefusal::TicketSource),
        }
        Ok(())
    }
}

/// What a running gateway serves and to whom. No reload may change it.
pub(crate) struct ServedIdentity {
    socket: PathBuf,
    machine_id: workspace_capability_ticket::MachineId,
    peer_auth: crate::peer_auth::GatewayPeerAuth,
    endpoint: agentstudio_gateway_contract::session_contract::EndpointRef,
    routes: crate::session::gateway_scope::SessionRoutes,
}

impl ServedIdentity {
    pub(crate) fn of(launch: &RemoteLinkLaunch) -> Self {
        Self {
            socket: launch.socket.clone(),
            machine_id: launch.machine_id,
            peer_auth: launch.peer_auth.clone(),
            endpoint: launch.endpoint.clone(),
            routes: launch.routes.clone(),
        }
    }

    /// Refuses settings that describe another gateway, naming the first difference.
    pub(crate) fn check_unchanged(&self, next: &RemoteLinkLaunch) -> Result<(), &'static str> {
        if next.socket != self.socket {
            return Err("the gateway socket changed");
        }
        if next.machine_id != self.machine_id {
            return Err("the machine id changed");
        }
        if next.peer_auth != self.peer_auth {
            return Err("the peer policy changed");
        }
        if next.endpoint != self.endpoint || next.routes != self.routes {
            return Err("the endpoint changed");
        }
        Ok(())
    }
}

pub(crate) struct RunningGateway {
    pub identity: ServedIdentity,
    pub refresh: TicketMode<CentralRefresh>,
    pub live_peer: ActivePeer,
    pub gateway: GatewayHandle,
    pub login_pause: Arc<LoginPauseCoordinator>,
    pub diagnostics: Arc<dyn DiagnosticSink>,
}
impl RunningGateway {
    pub async fn run_reload_loop<S: crate::session::session_source::SessionSource + 'static>(
        self,
        server: crate::unix_http::unix_gateway_server::GatewayServer<S>,
        config: impl ConfigSource,
        mut signals: impl LifecycleSignal,
    ) -> Result<(), Box<dyn Error>> {
        let Self {
            identity,
            refresh,
            mut live_peer,
            gateway,
            login_pause,
            diagnostics,
        } = self;
        let stop = CancellationToken::new();
        let serving = server.serve(stop.clone());
        tokio::pin!(serving);
        // A read may wait on the Router, so serving and stopping stay in the same select.
        let mut reload_due = false;
        loop {
            tokio::select! {
                result = &mut serving => {
                    result?;
                    break;
                },
                event = signals.next() => match event {
                    LifecycleEvent::Stop => {
                        stop.cancel();
                        serving.await?;
                        break;
                    }
                    LifecycleEvent::Stats => eprintln!("{}", format_gateway_stats_line(&gateway.stats())),
                    LifecycleEvent::Reload => reload_due = true,
                },
                next = config.read(), if reload_due => {
                    reload_due = false;
                    let next = match next {
                        Ok(next) => next,
                        Err(error) => {
                            eprintln!("{}", unread_launch(error));
                            continue;
                        }
                    };
                    if let Err(reason) = identity.check_unchanged(&next) {
                        diagnostics.emit(GatewayDiagnostic::ReloadRefused(reason.to_owned()));
                        continue;
                    }
                    if let Err(refusal) = refresh.reload(
                        next.mode, &mut live_peer, &gateway, &login_pause,
                    ) {
                        eprintln!("{refusal}");
                    }
                },
            }
        }
        eprintln!("{}", format_gateway_stats_line(&gateway.stats()));
        Ok(())
    }
}
/// Only this task waits for an in-flight call to release the Person-Link socket.
/// Newer requests replace pending ones while the gateway keeps serving.
pub(crate) async fn run_central_bearer_reloader(
    client: Arc<CentralPersonLinkClient>,
    mut updates: watch::Receiver<PendingProvider>,
    login_pause: Arc<LoginPauseCoordinator>,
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
            login_pause.wake_now();
        }
    }
}
