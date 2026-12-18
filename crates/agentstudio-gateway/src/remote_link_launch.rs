//! `agentstudio-gateway --remote-link <config>`: the gateway in front of a daemon on another
//! Mac (gw/DEL-02, gw/DEL-04). It dials the daemon only as Central's record introduces it,
//! presents the workspace ticket, and serves every session of the far Mac's endpoint on its
//! Unix socket through `LinkSessionSource`; `session_list` comes from Central, never over the
//! link (R38).
//!
//! With `central_person_link` the ticket is Central's (`sessions/DEL-23`): asked for over the
//! Person-Link before the dial (a refusal or no answer ends the process before it binds),
//! asked for again before each expiry on the process's one clock, and on `SIGHUP` after
//! reloading the bearer for the original URL. Each ticket is presented on the live connection.
//! The session list is Central's `listPersonSessions`
//! (`sessions/DEL-22`), read once at startup and again on every `session_list`, and each read
//! refreshes the link's addresses. Without it, the staged stand-in: the config's ticket, read
//! again on `SIGHUP`, and the config's session table.
//!
//! It serves nothing until the daemon accepted the ticket: a dial the handshake refuses (a
//! record whose key the far end does not hold, R40) or a refused ticket ends the process
//! with an error and no socket. After loss the gateway keeps serving its socket and retries
//! through the latest introduction. Only a staged pin can be replaced by SIGHUP.
//! Broker peers follow the subscription for the life of the gateway.
//! `SIGTERM` and `SIGINT` stop serving. Logs name events, never the ticket or bearer.

#[path = "remote_broker_launch.rs"]
mod remote_broker_launch;
use remote_broker_launch::BrokerLaunch;
use std::error::Error;
use std::path::Path;
use std::sync::Arc;

use agentstudio_link_core::{DirectoryFeedEvent, FeedApplyRefusal, PeerIdentityRecord};
use agentstudio_link_quiche::{
    GatewayCommand, GatewayHandle, GatewayOutput, GatewayOutputs, LinkClock, NegativeControls,
    PeerDirectory, SystemLinkClock, TokioLinkClock, WindowProfile, connect_gateway_introduced,
};
use agentstudio_link_wire::WorkspaceTicketBytes;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

use crate::approvals::central_approval_source::CentralPersonLinkApprovalSource;
use crate::remote::central_person_link::CentralPersonLinkClient;
use crate::remote::central_session_list::CentralSessionListClient;
use crate::remote::gateway_link_reconnector::{
    LinkLifecycleEvent, ReconnectTicketSource, TICKET_ANSWER_LIMIT, run_link_reconnector,
};
use crate::remote::gateway_reconnect_plan::{
    PeerReloadAction, PeerReloadRefusal, evaluate_peer_reload,
};
use crate::remote::link_session_addresses::{LinkSessionAddresses as _, ReplaceableLinkSessions};
use crate::remote::link_session_source::LinkSessionSource;
use crate::remote::person_link_session_list::PersonLinkSessionList;
use crate::remote::person_link_settings::{
    PersonLinkSettings, PersonLinkUrl, PersonUpgradeCredentialProvider,
};
use crate::remote::person_link_ticket_refresh::{TicketScope, keep_ticket_fresh};
use crate::remote::remote_cli_config::{
    GatewayPeerSource, GatewayTicketSource, RemoteLinkConfigError, RemoteLinkLaunch,
    RouterBrokerGatewayConfig, read_remote_link_config,
};
use crate::session::page_service::ReadLimits;
use crate::unix_http::unix_gateway_server::GatewayServer;

// A JSON type error can quote the offending value, including a credential.
fn config_refusal(error: RemoteLinkConfigError) -> String {
    match error {
        RemoteLinkConfigError::Malformed(_) => {
            "the config is not the gateway's remote-link config".to_owned()
        }
        other => other.to_string(),
    }
}

#[derive(Debug, thiserror::Error)]
enum ReloadRefusal {
    #[error("gateway-ticket-refresh-refused reason=the central link target changed")]
    CentralTarget,
    #[error("gateway-ticket-refresh-refused reason=the ticket source changed")]
    TicketSource,
    #[error("gateway-reload-refused reason={0}")]
    Peer(#[from] PeerReloadRefusal),
    #[error("gateway-reload-refused reason=the peer record was refused ({0})")]
    Directory(#[from] FeedApplyRefusal),
}

enum ActivePeer {
    Static(Box<LivePeer>),
    Broker {
        broker: RouterBrokerGatewayConfig,
        _feed: OwnedTask,
    },
}

struct LivePeer {
    initial: PeerIdentityRecord,
    current: PeerIdentityRecord,
    cursor: u64,
    directory: PeerDirectory,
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

// The file watch lives from startup. Central's reader becomes a pair of refresh tasks
// once the initial ticket has been accepted.
enum TicketMode<Central> {
    Central(Central),
    ConfigFile(watch::Sender<WorkspaceTicketBytes>),
}

type PendingProvider = std::sync::Mutex<Option<Box<dyn PersonUpgradeCredentialProvider>>>;
struct CentralRefresh {
    url: PersonLinkUrl,
    updates: watch::Sender<PendingProvider>,
    _reloader: OwnedTask,
    _refreshing: OwnedTask,
}

impl TicketMode<CentralRefresh> {
    fn reload(
        &self,
        source: GatewayTicketSource,
        peer: GatewayPeerSource,
        live_peer: &mut ActivePeer,
        gateway: &GatewayHandle,
        wake: &watch::Sender<u64>,
    ) -> Result<(), ReloadRefusal> {
        let (live_peer, peer) = match (live_peer, peer) {
            (ActivePeer::Static(live), GatewayPeerSource::Static(peer)) => (live, peer),
            (ActivePeer::Broker { broker, .. }, GatewayPeerSource::RouterBroker(next))
                if *broker == next =>
            {
                return match (self, source) {
                    (Self::Central(refresh), GatewayTicketSource::BrokerPersonLink { url, .. })
                        if url == refresh.url =>
                    {
                        Ok(())
                    }
                    _ => Err(ReloadRefusal::CentralTarget),
                };
            }
            _ => return Err(ReloadRefusal::CentralTarget),
        };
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

/// A spawned task, stopped when the gateway ends.
struct OwnedTask(tokio::task::JoinHandle<()>);

impl Drop for OwnedTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Runs the gateway for the config at `config_path` until `SIGTERM` or `SIGINT`.
pub async fn run_remote_link(config_path: &Path) -> Result<(), Box<dyn Error>> {
    // Installed first, so a SIGHUP while starting never ends the process.
    let mut hangup = signal(SignalKind::hangup())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let launch = read_remote_link_config(config_path).map_err(config_refusal)?;
    // The process's one clock, made here and passed down.
    let clock: Arc<dyn LinkClock> = match launch.utc_origin_unix_ms {
        Some(origin) => Arc::new(TokioLinkClock::starting_now(origin)),
        None => Arc::new(SystemLinkClock::starting_now()),
    };
    let central_machine_id = launch
        .central_machine_id()
        .ok_or("the machine id is not one Central names")?;
    let RemoteLinkLaunch {
        socket,
        endpoint,
        routes,
        peer_auth,
        machine_id,
        peer_source,
        ticket_source,
        central_session_list,
        sessions,
        ..
    } = launch;
    let central_ticket = async |settings: PersonLinkSettings, workspace_ids| {
        let url = settings.url.clone();
        let client = Arc::new(CentralPersonLinkClient::new(settings, clock.clone()));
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
    let directory = PeerDirectory::new();
    let (mut live_peer, (ticket, mode, reconnect_tickets)) = match (peer_source, ticket_source) {
        (
            GatewayPeerSource::RouterBroker(target),
            GatewayTicketSource::BrokerPersonLink {
                broker,
                url,
                workspace_ids,
            },
        ) if target == broker => {
            let (launch, settings) =
                BrokerLaunch::prepare(&broker, url, machine_id, clock.clone())?;
            let tickets = central_ticket(settings, workspace_ids).await?;
            let live = ActivePeer::Broker {
                broker,
                _feed: launch.subscribe(&directory).await?,
            };
            (live, tickets)
        }
        (GatewayPeerSource::Static(peer), source) => {
            let tickets = match source {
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
                GatewayTicketSource::BrokerPersonLink { .. } => {
                    return Err("broker ticket with file pin".into());
                }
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
        _ => return Err("inconsistent peer and ticket sources".into()),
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
    let initial_connection = match connect_gateway_introduced(
        &gateway,
        &directory,
        machine_id,
        ticket,
        WindowProfile::Narrow,
    )
    .await
    {
        Ok(dial) => dial.connection,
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
        gateway.clone(),
        directory,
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
    let mut server =
        GatewayServer::bind_scoped(&socket, source, routes.scope.clone(), ReadLimits::CANDIDATE)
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
            let refreshing = OwnedTask(tokio::spawn(keep_ticket_fresh(
                reader.client,
                clock.clone(),
                reader.scope,
                reader.expires_at_ms,
                refresh_rings,
                move |ticket| presenter.send(GatewayCommand::RefreshWorkspaceTicket(ticket)),
            )));
            TicketMode::Central(CentralRefresh {
                url: reader.url,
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
    let stop = CancellationToken::new();
    let serving = server.serve(stop.clone());
    tokio::pin!(serving);
    loop {
        tokio::select! {
            result = &mut serving => return result.map_err(Into::into),
            _ = hangup.recv() => {
                let next = match read_remote_link_config(config_path) {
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
                    next.ticket_source, next.peer_source, &mut live_peer, &gateway, &reconnect_wake,
                ) {
                    eprintln!("{refusal}");
                }
            },
            _ = terminate.recv() => break,
            _ = interrupt.recv() => break,
        }
    }
    stop.cancel();
    serving.await?;
    Ok(())
}

/// Only this task waits for an in-flight call to release the Person-Link socket.
/// Newer requests replace pending ones while the gateway keeps serving.
async fn run_central_bearer_reloader(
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
