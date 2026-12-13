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
//! with an error and no socket. A link lost later is told to the screen as `lost`; dialling
//! again belongs to whoever holds Central's introduction, not this process. `SIGTERM` and
//! `SIGINT` stop serving. Each line it prints names an event, never the ticket or the bearer.

use std::error::Error;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use agentstudio_link_core::DirectoryFeedEvent;
use agentstudio_link_quiche::{
    GatewayCommand, GatewayHandle, GatewayOutput, GatewayOutputs, LinkClock, NegativeControls,
    PeerDirectory, SystemLinkClock, TokioLinkClock, WindowProfile, connect_gateway_introduced,
};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

use crate::approvals::central_approval_source::CentralPersonLinkApprovalSource;
use crate::remote::central_person_link::CentralPersonLinkClient;
use crate::remote::central_session_list::CentralSessionListClient;
use crate::remote::link_session_addresses::{LinkSessionAddresses as _, ReplaceableLinkSessions};
use crate::remote::link_session_source::LinkSessionSource;
use crate::remote::person_link_session_list::PersonLinkSessionList;
use crate::remote::person_link_settings::{PersonBearerToken, PersonLinkUrl};
use crate::remote::person_link_ticket_refresh::{TicketScope, keep_ticket_fresh};
use crate::remote::remote_cli_config::{
    GatewayTicketSource, RemoteLinkLaunch, read_remote_link_config,
};
use crate::session::page_service::ReadLimits;
use crate::unix_http::unix_gateway_server::GatewayServer;

/// The longest the gateway waits, on its one clock, for the daemon's answer to its ticket.
const TICKET_ANSWER_LIMIT: Duration = Duration::from_secs(30);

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
    let launch = read_remote_link_config(config_path)?;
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
        machine_id,
        peer,
        ticket_source,
        central_session_list,
        sessions,
        ..
    } = launch;
    let (ticket, central) = match ticket_source {
        GatewayTicketSource::ConfigFile(ticket) => (ticket, None),
        GatewayTicketSource::CentralPersonLink {
            settings,
            workspace_ids,
        } => {
            let url = settings.url.clone();
            let client = Arc::new(CentralPersonLinkClient::new(settings, clock.clone()));
            let scope = TicketScope {
                machine_id: central_machine_id.clone(),
                workspace_ids,
            };
            let issued = match client
                .issue_machine_capability_ticket(
                    scope.machine_id.clone(),
                    scope.workspace_ids.clone(),
                )
                .await
            {
                Ok(issued) => issued,
                Err(error) => {
                    eprintln!("gateway-link-refused stage=central reason={error}");
                    return Err("Central issued no workspace ticket".into());
                }
            };
            eprintln!("gateway-central-ticket-issued");
            let reader = CentralReader {
                client,
                url,
                scope,
                expires_at_ms: issued.expires_at_ms,
            };
            (issued.ticket, Some(reader))
        }
    };

    let (gateway, outputs) = GatewayHandle::new(clock.clone(), NegativeControls::none());
    let (first_answer, answered) = oneshot::channel();
    const HANDOFF_QUEUE_CAPACITY: usize = 64;
    let (to_source, source_outputs) = mpsc::channel(HANDOFF_QUEUE_CAPACITY);
    tokio::spawn(hand_on_outputs(outputs, to_source, first_answer));
    let directory = PeerDirectory::new();
    directory
        .apply(DirectoryFeedEvent::Snapshot {
            cursor: 1,
            records: vec![peer],
        })
        .map_err(|refusal| format!("the peer record was refused: {refusal:?}"))?;
    if let Err(error) = connect_gateway_introduced(
        &gateway,
        &directory,
        machine_id,
        ticket,
        WindowProfile::Narrow,
    )
    .await
    {
        eprintln!("gateway-link-refused stage=dial reason={error}");
        return Err(error.into());
    }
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

    let addresses = ReplaceableLinkSessions::new(sessions.readable_sessions());
    let source_outputs = futures_util::stream::unfold(source_outputs, |mut outputs| async move {
        outputs.recv().await.map(|output| (output, outputs))
    });
    let commands = gateway.clone();
    // The ticket was accepted: the current connection admits reads, and commands too (M4).
    let admitting = gateway.current_connection();
    let source = LinkSessionSource::new(
        Arc::new(move |command| commands.send(command)),
        source_outputs,
        Arc::new(addresses.clone()),
    )
    .with_command_driving(clock.clone(), admitting);
    let mut server = GatewayServer::bind_for_endpoint_with_read_limits(
        &socket,
        source,
        endpoint.clone(),
        ReadLimits::CANDIDATE,
    )
    .await?;
    let (refresh_now, refresh_rings) = mpsc::channel(1);
    let mut reload_seq: u64 = 0;
    let on_central = match central {
        Some(reader) => {
            // Approvals are listed and answered as the signed-in person over the same
            // Person-Link, never over the link (R51).
            server = server.with_approval_source(CentralPersonLinkApprovalSource::new(
                reader.client.clone(),
                central_machine_id.clone(),
            ));
            let list = PersonLinkSessionList::new(
                reader.client.clone(),
                addresses,
                endpoint,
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
            server = server.with_central_session_list(list);
            let (reload_tx, reload_rx) =
                watch::channel::<(u64, Option<PersonBearerToken>)>((0, None));
            let reloader = OwnedTask(tokio::spawn(run_central_bearer_reloader(
                reader.client.clone(),
                reload_rx,
                refresh_now.clone(),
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
            Some((reader.url, reload_tx, reloader, refreshing))
        }
        None => {
            if let Some(address) = central_session_list {
                server = server.with_central_session_list(CentralSessionListClient::new(address));
            }
            None
        }
    };
    let stop = CancellationToken::new();
    let serving = server.serve(stop.clone());
    tokio::pin!(serving);
    loop {
        tokio::select! {
            result = &mut serving => return result.map_err(Into::into),
            _ = hangup.recv() => {
                let source = read_remote_link_config(config_path).map(|next| next.ticket_source);
                match (&on_central, source) {
                    (Some((url, reload_tx, _, _)), Ok(GatewayTicketSource::CentralPersonLink { settings, .. })) => {
                        if settings.url != *url {
                            eprintln!("gateway-ticket-refresh-refused reason=the central link target changed");
                            continue;
                        }
                        reload_seq = reload_seq.wrapping_add(1);
                        if reload_tx.send((reload_seq, Some(settings.bearer))).is_ok() {
                            eprintln!("gateway-central-bearer-reload-queued");
                        }
                    }
                    (None, Ok(GatewayTicketSource::ConfigFile(ticket))) => {
                        // Printed before the send, so the daemon's answer never precedes it.
                        eprintln!("gateway-ticket-refresh-sent");
                        gateway.send(GatewayCommand::RefreshWorkspaceTicket(ticket));
                    }
                    (_, Ok(_)) => {
                        eprintln!("gateway-ticket-refresh-refused reason=the ticket source changed");
                    }
                    (_, Err(error)) => eprintln!("gateway-ticket-refresh-refused reason={error}"),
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
    mut updates: watch::Receiver<(u64, Option<PersonBearerToken>)>,
    refresh_now: mpsc::Sender<()>,
) {
    while updates.changed().await.is_ok() {
        let next = updates.borrow_and_update().1.clone();
        if let Some(bearer) = next {
            if client.update_bearer(bearer).await {
                eprintln!("gateway-central-bearer-reloaded");
            }
            let _ = refresh_now.try_send(());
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
) {
    let mut first_answer = Some(first_answer);
    while let Some(output) = outputs.recv().await {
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
    }
}
