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

use crate::remote_broker_launch::{BrokerLaunch, OwnedTask};
use std::{error::Error, path::Path, sync::Arc};

use agentstudio_link_core::DirectoryFeedEvent;
use agentstudio_link_quiche::{
    GatewayCommand, GatewayHandle, GatewayOutput, GatewayOutputs, LinkClock, NegativeControls,
    PeerDirectory, SystemLinkClock, TokioLinkClock,
};

use crate::{
    desktop_lifecycle::{ConfigSource, FileConfigSource, LifecycleSignal},
    desktop_link_dialer::{QuicheLinkDialer, QuichePeerDirectoryAdapter},
    remote_reload_loop::{
        ActivePeer, CentralRefresh, LivePeer, PendingProvider, RunningGateway, ServedIdentity,
        TicketMode, config_refusal, run_central_bearer_reloader,
    },
};
use agentstudio_gateway_core::ports::{link_dialer::LinkDialer, peer_directory::PeerDirectoryPort};
use agentstudio_router_broker::peer_transport::LocalPeerAuthenticator;
use tokio::sync::{mpsc, oneshot, watch};

use crate::approvals::central_approval_source::CentralPersonLinkApprovalSource;
use crate::remote::central_person_link::CentralPersonLinkClient;
use crate::remote::central_session_list::CentralSessionListClient;
use crate::remote::gateway_link_reconnector::{
    LinkLifecycleEvent, ReconnectTicketSource, TICKET_ANSWER_LIMIT, run_link_reconnector,
};

use crate::remote::link_session_addresses::{LinkSessionAddresses as _, ReplaceableLinkSessions};
use crate::remote::link_session_source::LinkSessionSource;
use crate::remote::person_link_session_list::PersonLinkSessionList;
use crate::remote::person_link_settings::{PersonLinkSettings, PersonLinkUrl};
use crate::remote::person_link_ticket_refresh::{TicketScope, keep_ticket_fresh};
use crate::remote::remote_cli_config::{
    GatewayLinkMode, GatewayTicketSource, RemoteLinkLaunch, read_remote_link_config,
};
use crate::session::page_service::ReadLimits;
use crate::unix_http::unix_gateway_server::GatewayServer;

/// The daemon's first answer to the presented ticket.
enum TicketAnswer {
    Accepted,
    Refused(String),
}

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
    serve_remote_link(launch, clock, broker_authenticator, config, signals).await
}

/// Serves `launch` until `signals` stops it, reading `config` again on each reload.
pub(crate) async fn serve_remote_link(
    launch: RemoteLinkLaunch,
    clock: Arc<dyn LinkClock>,
    broker_authenticator: Arc<dyn LocalPeerAuthenticator>,
    config: impl ConfigSource,
    signals: impl LifecycleSignal,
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
            )?;
            let tickets = central_ticket(settings, workspace_ids).await?;
            let live = ActivePeer::Broker {
                broker,
                _feed: launch.subscribe(&directory.0).await?,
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

    let (gateway, outputs) = GatewayHandle::new(clock.clone(), NegativeControls::none());
    let (first_answer, answered) = oneshot::channel();
    const HANDOFF_QUEUE_CAPACITY: usize = 64;
    let (to_source, source_outputs) = mpsc::channel(HANDOFF_QUEUE_CAPACITY);
    let (events, lifecycle) = mpsc::unbounded_channel();
    let (reconnect_wake, wake) = watch::channel(0_u64);
    let _handoff = OwnedTask(tokio::spawn(hand_on_outputs(
        outputs,
        to_source,
        first_answer,
        events,
    )));
    let dialer = Arc::new(QuicheLinkDialer {
        gateway: gateway.clone(),
        directory,
    });
    let initial_connection = match dialer.dial_introduced(machine_id, ticket).await {
        Ok(connection) => connection,
        Err(error) => {
            eprintln!("gateway-link-refused stage=dial reason={error}");
            return Err(error.into());
        }
    };
    let limit = clock.sleep_until(clock.now().after(TICKET_ANSWER_LIMIT));
    let answer = tokio::select! {
        answer = answered => answer.ok(),
        () = limit => None,
    };
    match answer {
        Some(TicketAnswer::Accepted) => {}
        Some(TicketAnswer::Refused(reason)) => {
            eprintln!("gateway-link-refused stage=ticket reason={reason}");
            return Err("the daemon refused the workspace ticket".into());
        }
        None => {
            eprintln!("gateway-link-refused stage=ticket reason=no-answer");
            return Err("the daemon never answered the workspace ticket".into());
        }
    }

    let _reconnector = OwnedTask(tokio::spawn(run_link_reconnector(
        crate::remote::gateway_link_reconnector::ReconnectPorts {
            gateway: dialer,
            clock: clock.clone(),
            diagnostics: Arc::new(crate::desktop_diagnostics::StderrDiagnosticSink),
        },
        machine_id,
        reconnect_tickets,
        initial_connection,
        lifecycle,
        wake,
    )));
    let addresses = ReplaceableLinkSessions::new(sessions.readable_sessions());
    let source_outputs = futures_util::stream::unfold(source_outputs, |mut outputs| async move {
        outputs.recv().await.map(|output| (output, outputs))
    });
    let commands = gateway.clone();
    // The ticket was accepted: the current connection admits reads, and commands too (M4).
    let admitting = Some(initial_connection);
    let source = LinkSessionSource::new(
        Arc::new(move |command| commands.send(command)),
        source_outputs,
        Arc::new(addresses.clone()),
    )
    .with_command_driving(clock.clone(), admitting);
    let mut server = GatewayServer::bind_on_clock(
        &socket,
        source,
        routes.scope.clone(),
        ReadLimits::CANDIDATE,
        clock.clone(),
    )
    .await?
    .with_peer_auth(peer_auth.clone());
    let refresh = match mode {
        TicketMode::Central(reader) => {
            // Approvals are listed and answered as the signed-in person over the same
            // Person-Link, never over the link (R51).
            server = server.with_approval_source(CentralPersonLinkApprovalSource::new(
                reader.client.clone(),
                central_machine_id.clone(),
            ));
            let list = PersonLinkSessionList::new(
                reader.client.clone(),
                addresses,
                routes.clone(),
                central_machine_id,
                clock.clone(),
            );
            // Once now, so a target is readable before the screen lists anything.
            match list.refresh(None).await {
                Ok(listed) => eprintln!(
                    "gateway-session-list-read sessions={}",
                    listed.sessions.len()
                ),
                Err(error) => eprintln!("gateway-session-list-unread reason={error}"),
            }
            server = server
                .with_central_session_list(list)
                .with_workspace_ext_source(
                    crate::remote::person_link_session_create::LinkWorkspaceExtSource(
                        reader.client.clone(),
                    ),
                );
            let (refresh_now, refresh_rings) = mpsc::channel(1);
            let (reload_tx, reload_rx) =
                watch::channel::<PendingProvider>(std::sync::Mutex::new(None));
            let reloader = OwnedTask(tokio::spawn(run_central_bearer_reloader(
                reader.client.clone(),
                reload_rx,
                refresh_now,
                reconnect_wake.clone(),
            )));
            let presenter = gateway.clone();
            let workspace_ids = reader.scope.workspace_ids.clone();
            let refreshing = OwnedTask(tokio::spawn(keep_ticket_fresh(
                reader.client,
                std::sync::Arc::new(crate::desktop_diagnostics::StderrDiagnosticSink),
                clock.clone(),
                reader.scope,
                reader.expires_at_ms,
                refresh_rings,
                move |ticket| presenter.send(GatewayCommand::RefreshWorkspaceTicket(ticket)),
            )));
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
        reconnect_wake,
    }
    .run_reload_loop(server, config, signals)
    .await
}
/// Reads the link's outputs for the life of the process: names each link event on stderr,
/// tells the launcher the daemon's first answer to the ticket, and hands every output on to
/// the session source.
async fn hand_on_outputs(
    mut outputs: GatewayOutputs,
    to_source: mpsc::Sender<GatewayOutput>,
    first_answer: oneshot::Sender<TicketAnswer>,
    events: mpsc::UnboundedSender<LinkLifecycleEvent>,
) {
    let mut first_answer = Some(first_answer);
    while let Some(output) = outputs.recv().await {
        let event = match &output {
            GatewayOutput::WorkspaceTicketAccepted { connection, .. } => {
                Some(LinkLifecycleEvent::TicketAccepted(*connection))
            }
            GatewayOutput::WorkspaceTicketRefused { connection, .. } => {
                Some(LinkLifecycleEvent::TicketRefused(*connection))
            }
            // A reload during the handshake can retire the dial before it ever establishes.
            GatewayOutput::IntroductionRefused { connection, .. }
            | GatewayOutput::ConnectionLost { connection } => {
                Some(LinkLifecycleEvent::ConnectionLost(*connection))
            }
            _ => None,
        };
        let answer = match &output {
            GatewayOutput::WorkspaceTicketAccepted {
                grant_generation, ..
            } => {
                eprintln!("gateway-link ticket-accepted grant_generation={grant_generation}");
                Some(TicketAnswer::Accepted)
            }
            GatewayOutput::WorkspaceTicketRefused { reason, .. } => {
                eprintln!("gateway-link ticket-refused reason={reason:?}");
                Some(TicketAnswer::Refused(format!("{reason:?}")))
            }
            GatewayOutput::ConnectionLost { .. } => {
                eprintln!("gateway-link connection-lost");
                Some(TicketAnswer::Refused("connection-lost".to_owned()))
            }
            GatewayOutput::PeerIdentityNotCurrent { reason, .. } => {
                eprintln!("gateway-link peer-identity-not-current reason={reason:?}");
                Some(TicketAnswer::Refused(
                    "peer-identity-not-current".to_owned(),
                ))
            }
            GatewayOutput::IntroductionRefused { refusal, .. } => {
                eprintln!("gateway-link introduction-refused reason={refusal:?}");
                Some(TicketAnswer::Refused("introduction-refused".to_owned()))
            }
            _ => None,
        };
        if let Some(answer) = answer
            && let Some(waiting) = first_answer.take()
        {
            let _ = waiting.send(answer);
        }
        if to_source.send(output).await.is_err() {
            return;
        }
        if let Some(event) = event {
            let _ = events.send(event);
        }
    }
}

#[cfg(test)]
#[path = "remote_link_launch_test.rs"]
mod tests;
