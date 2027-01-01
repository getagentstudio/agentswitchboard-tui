//! `agentstudio-gateway --remote-link <config>` serves the remote daemon through
//! `LinkSessionSource` (gw/DEL-02, gw/DEL-04). It binds the Unix socket only after
//! the daemon proves its identity (R40) and accepts the workspace ticket.
//! On connection loss it keeps the socket and retries with the latest introduction.
//!
//! Central's Person-Link issues tickets before dial and before expiry (sessions/DEL-23).
//! `listPersonSessions` refreshes addresses at startup and on each `session_list`
//! via Central (sessions/DEL-22, R38). Staged builds can use a file ticket and table.
//!
//! Broker peers follow their subscription. SIGHUP confirms the original broker,
//! Person-Link URL and workspace scope. Only a static launch can reload a pin
//! and queue a replacement bearer or file ticket.
//! `SIGTERM` and `SIGINT` stop serving. Logs name events, never the ticket or bearer.

use crate::remote_broker_launch::BrokerLaunch;
use std::{error::Error, path::Path, sync::Arc};

use agentstudio_link_core::DirectoryFeedEvent;
use agentstudio_link_quiche::{LinkClock, PeerDirectory, SystemLinkClock, TokioLinkClock};

use crate::{
    desktop_diagnostics::StderrDiagnosticSink,
    desktop_lifecycle::{ConfigSource, FileConfigSource, LifecycleSignal},
    desktop_link_dialer::QuichePeerDirectoryAdapter,
    remote_reload_loop::{
        ActivePeer, CentralRefresh, LivePeer, PendingProvider, RunningGateway, ServedIdentity,
        TicketMode, config_refusal, run_central_bearer_reloader,
    },
};
use agentstudio_gateway_core::ports::{
    diagnostic_sink::DiagnosticSink, peer_directory::PeerDirectoryPort,
};
use agentstudio_router_broker::peer_transport::LocalPeerAuthenticator;
use tokio::sync::watch;

use crate::approvals::central_approval_source::CentralPersonLinkApprovalSource;
use crate::remote::central_person_link::CentralPersonLinkClient;
use crate::remote::central_session_list::CentralSessionListClient;
use crate::remote::gateway_link_reconnector::ReconnectTicketSource;

use crate::remote::link_session_addresses::{LinkSessionAddresses as _, ReplaceableLinkSessions};
use crate::remote::login_pause::LoginPauseCoordinator;
use crate::remote::machine_link_tasks::{
    OwnedTask, keep_link_ticket_fresh, link_session_source, open_machine_link,
};
use crate::remote::person_link_session_list::PersonLinkSessionList;
use crate::remote::person_link_settings::{PersonLinkSettings, PersonLinkUrl};
use crate::remote::person_link_ticket_refresh::TicketScope;
use crate::remote::person_login_watch::watch_person_login_ready;
use crate::remote::remote_cli_config::{
    GatewayLinkMode, GatewayTicketSource, RemoteLinkLaunch, read_remote_link_config,
};
use crate::session::page_service::ReadLimits;
use crate::unix_http::unix_gateway_server::GatewayServer;

/// Central's Person-Link for this run, once its first ticket is in hand.
struct CentralReader {
    client: Arc<CentralPersonLinkClient>,
    url: PersonLinkUrl,
    scope: TicketScope,
    expires_at_ms: u64,
}

/// Runs the gateway for the config at `config_path` until `signals` stops it.
pub async fn run_remote_link(
    config_path: &Path,
    broker_authenticator: Arc<dyn LocalPeerAuthenticator>,
    signals: impl LifecycleSignal,
) -> Result<(), Box<dyn Error>> {
    let launch = read_remote_link_config(config_path).map_err(config_refusal)?;
    // The process's one clock, made here and passed down.
    let clock: Arc<dyn LinkClock> = match launch.utc_origin_unix_ms {
        Some(origin) => Arc::new(TokioLinkClock::starting_now(origin)),
        None => Arc::new(SystemLinkClock::starting_now()),
    };
    let config = FileConfigSource(config_path);
    let diagnostics = Arc::new(StderrDiagnosticSink);
    serve_remote_link(
        launch,
        clock,
        broker_authenticator,
        config,
        signals,
        diagnostics,
    )
    .await
}

/// Serves `launch` until `signals` stops it, reading `config` again on each reload.
pub(crate) async fn serve_remote_link(
    launch: RemoteLinkLaunch,
    clock: Arc<dyn LinkClock>,
    broker_authenticator: Arc<dyn LocalPeerAuthenticator>,
    config: impl ConfigSource,
    signals: impl LifecycleSignal,
    diagnostics: Arc<dyn DiagnosticSink>,
) -> Result<(), Box<dyn Error>> {
    let central_machine_id = launch
        .central_machine_id()
        .ok_or("the machine id is not one Central names")?;
    let identity = ServedIdentity::of(&launch);
    let RemoteLinkLaunch {
        socket,
        routes,
        peer_auth,
        machine_id,
        mode,
        central_session_list,
        sessions,
        ..
    } = launch;
    let central_ticket = async |settings: PersonLinkSettings, workspace_ids| {
        let url = settings.url.clone();
        let client = Arc::new(crate::desktop_central_transport::desktop_client(
            settings,
            clock.clone(),
        ));
        let scope = TicketScope {
            machine_id: central_machine_id.clone(),
            workspace_ids,
        };
        let issued = match client
            .issue_machine_capability_ticket(scope.machine_id.clone(), scope.workspace_ids.clone())
            .await
        {
            Ok(issued) => issued,
            Err(error) => {
                eprintln!("gateway-link-refused stage=central reason={error}");
                return Err("Central issued no workspace ticket");
            }
        };
        eprintln!("gateway-central-ticket-issued");
        let reader = CentralReader {
            client,
            url,
            scope,
            expires_at_ms: issued.expires_at_ms,
        };
        let tickets = ReconnectTicketSource::Central {
            client: reader.client.clone(),
            scope: reader.scope.clone(),
        };
        Ok((issued.ticket, TicketMode::Central(reader), tickets))
    };
    let login_pause = Arc::new(LoginPauseCoordinator::new());
    let directory = QuichePeerDirectoryAdapter(PeerDirectory::new());
    let (live_peer, (ticket, mode, reconnect_tickets)) = match mode {
        GatewayLinkMode::RouterBroker {
            broker,
            url,
            workspace_ids,
        } => {
            let (launch, settings) = BrokerLaunch::prepare(
                &broker,
                url,
                machine_id,
                clock.clone(),
                broker_authenticator,
                login_pause.clone(),
            )?;
            let marker_path = launch.marker_path();
            let tickets = central_ticket(settings, workspace_ids).await?;
            let live = ActivePeer::Broker {
                broker,
                _feed: launch.subscribe(&directory.0).await?,
                _login_watch: OwnedTask(tokio::spawn(watch_person_login_ready(
                    marker_path,
                    clock.clone(),
                    login_pause.clone(),
                ))),
            };
            (live, tickets)
        }
        GatewayLinkMode::Static {
            peer,
            ticket_source,
        } => {
            let tickets = match ticket_source {
                GatewayTicketSource::ConfigFile(ticket) => {
                    let (tx, rx) = watch::channel(ticket.clone());
                    (
                        ticket,
                        TicketMode::ConfigFile(tx),
                        ReconnectTicketSource::ConfigFile(rx),
                    )
                }
                GatewayTicketSource::CentralPersonLink {
                    settings,
                    workspace_ids,
                } => central_ticket(settings, workspace_ids).await?,
            };
            directory
                .apply(DirectoryFeedEvent::Snapshot {
                    cursor: 1,
                    records: vec![peer.clone()],
                })
                .map_err(|refusal| format!("the peer record was refused: {refusal:?}"))?;
            let live = ActivePeer::Static(Box::new(LivePeer {
                initial: peer.clone(),
                current: peer,
                cursor: 1,
                directory: directory.clone(),
            }));
            (live, tickets)
        }
    };

    let link = open_machine_link(machine_id, ticket, directory.clone(), clock.clone()).await?;
    let gateway = link.gateway;
    // The link lives as long as this gateway serves.
    let _connection = link.open_connection;
    let _handoff = link.handoff;
    let _reconnector =
        link.redial
            .keep_connected(reconnect_tickets, diagnostics.clone(), login_pause.clone());
    let addresses = ReplaceableLinkSessions::new(sessions.readable_sessions());
    let source_outputs = futures_util::stream::unfold(link.outputs, |mut outputs| async move {
        outputs.recv().await.map(|output| (output, outputs))
    });
    // The ticket was accepted: the current connection admits reads, and commands too (M4).
    let source = link_session_source(
        gateway.clone(),
        link.connection,
        source_outputs,
        Arc::new(addresses.clone()),
        clock.clone(),
    );
    let tickets = match &mode {
        TicketMode::Central(reader) => ReconnectTicketSource::Central {
            client: reader.client.clone(),
            scope: reader.scope.clone(),
        },
        TicketMode::ConfigFile(latest) => ReconnectTicketSource::ConfigFile(latest.subscribe()),
    };
    let source = crate::remote::observation_dialer::ObservationDialer {
        machine: machine_id,
        tickets,
        directory,
        clock: clock.clone(),
        addresses: Arc::new(addresses.clone()),
        diagnostics: diagnostics.clone(),
        login_pause: login_pause.clone(),
    }
    .install(source);
    let mut server = GatewayServer::bind_on_clock(
        &socket,
        source,
        routes.scope.clone(),
        ReadLimits::CANDIDATE,
        clock.clone(),
    )
    .await?
    .with_peer_auth(peer_auth.clone());
    if matches!(&live_peer, ActivePeer::Broker { .. }) {
        server = server.with_local_activity();
    }
    let _initial_directory;
    let refresh = match mode {
        TicketMode::Central(reader) => {
            // Approvals are listed and answered as the signed-in person over the same
            // Person-Link, never over the link (R51).
            server = server.with_approval_source(CentralPersonLinkApprovalSource::new(
                reader.client.clone(),
                central_machine_id.clone(),
                addresses.clone(),
            ));
            let list = PersonLinkSessionList::new(
                reader.client.clone(),
                addresses.clone(),
                routes.clone(),
                central_machine_id.clone(),
                clock.clone(),
            );
            let list = match &live_peer {
                ActivePeer::Broker { .. } => list,
                ActivePeer::Static(_) => list.remote_peer(),
            };
            let list = Arc::new(list);
            let loading = list.clone();
            let (settled, readiness) = tokio::sync::oneshot::channel();
            _initial_directory = OwnedTask(tokio::spawn(async move {
                if let Err(error) = loading.initial_refresh().await {
                    eprintln!("gateway-session-list-unread reason={error}");
                }
                let _ = settled.send(());
            }));
            server = server
                .with_directory_readiness(readiness)
                .with_central_session_list(list)
                .with_workspace_ext_source(
                    crate::remote::person_link_session_create::LinkWorkspaceExtSource(
                        reader.client.clone(),
                        central_machine_id,
                        addresses,
                    ),
                );
            let (reload_tx, reload_rx) =
                watch::channel::<PendingProvider>(std::sync::Mutex::new(None));
            let reloader = OwnedTask(tokio::spawn(run_central_bearer_reloader(
                reader.client.clone(),
                reload_rx,
                login_pause.clone(),
            )));
            let workspace_ids = reader.scope.workspace_ids.clone();
            let refreshing = keep_link_ticket_fresh(
                link.renewal,
                reader.client,
                diagnostics.clone(),
                clock.clone(),
                reader.scope,
                reader.expires_at_ms,
                link.refresh_requests,
                login_pause.clone(),
            );
            TicketMode::Central(CentralRefresh {
                url: reader.url,
                workspace_ids,
                updates: reload_tx,
                _reloader: reloader,
                _refreshing: refreshing,
            })
        }
        TicketMode::ConfigFile(tx) => {
            if let Some(address) = central_session_list {
                server = server.with_central_session_list(
                    CentralSessionListClient::new(address)
                        .with_routes(routes.clone(), central_machine_id.to_string()),
                );
            }
            TicketMode::ConfigFile(tx)
        }
    };
    RunningGateway {
        identity,
        refresh,
        live_peer,
        gateway,
        login_pause,
        diagnostics,
    }
    .run_reload_loop(server, config, signals)
    .await
}

#[cfg(test)]
#[path = "remote_link_launch_test.rs"]
mod tests;
