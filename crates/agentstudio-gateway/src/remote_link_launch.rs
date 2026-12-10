//! `agentstudio-gateway --remote-link <config>`: the gateway in front of a daemon on another
//! Mac (gw/DEL-02, gw/DEL-04). It dials the daemon only as Central's record introduces it,
//! presents the workspace ticket, and serves every session of the far Mac's endpoint on its
//! Unix socket through `LinkSessionSource`; `session_list` comes from Central, never over the
//! link (R38).
//!
//! It serves nothing until the daemon accepted the ticket: a dial the handshake refuses (a
//! record whose key the far end does not hold, R40) or a refused ticket ends the process
//! with an error and no socket. A link lost later is told to the screen as `lost`; dialling
//! again belongs to whoever holds Central's introduction, not this process.
//!
//! `SIGHUP` reads the config again and presents its ticket on the live connection (the
//! staged stand-in for Central's ticket refresh). `SIGTERM` and `SIGINT` stop serving.
//! Each line it prints names a link event, never the ticket.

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
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::remote::central_session_list::CentralSessionListClient;
use crate::remote::link_session_source::LinkSessionSource;
use crate::remote::remote_cli_config::{RemoteLinkLaunch, read_remote_link_config};
use crate::session::page_service::ReadLimits;
use crate::unix_http::unix_gateway_server::GatewayServer;

/// The longest the gateway waits, on its one clock, for the daemon's answer to its ticket.
const TICKET_ANSWER_LIMIT: Duration = Duration::from_secs(30);

/// The daemon's first answer to the presented ticket.
enum TicketAnswer {
    Accepted,
    Refused(String),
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
    let (gateway, outputs) = GatewayHandle::new(clock.clone(), NegativeControls::none());
    let (first_answer, answered) = oneshot::channel();
    let (to_source, source_outputs) = mpsc::unbounded_channel();
    tokio::spawn(hand_on_outputs(outputs, to_source, first_answer));

    let RemoteLinkLaunch {
        socket,
        endpoint,
        machine_id,
        peer,
        ticket,
        central_session_list,
        sessions,
        ..
    } = launch;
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

    let source_outputs = futures_util::stream::unfold(source_outputs, |mut outputs| async move {
        outputs.recv().await.map(|output| (output, outputs))
    });
    let commands = gateway.clone();
    let source = LinkSessionSource::new(
        Arc::new(move |command| commands.send(command)),
        source_outputs,
        Arc::new(sessions),
    );
    let mut server = GatewayServer::bind_for_endpoint_with_read_limits(
        &socket,
        source,
        endpoint,
        ReadLimits::CANDIDATE,
    )
    .await?;
    if let Some(address) = central_session_list {
        server = server.with_central_session_list(CentralSessionListClient::new(address));
    }
    let stop = CancellationToken::new();
    let serving = server.serve(stop.clone());
    tokio::pin!(serving);
    loop {
        tokio::select! {
            result = &mut serving => return result.map_err(Into::into),
            _ = hangup.recv() => match read_remote_link_config(config_path) {
                Ok(next) => {
                    // Printed before the send, so the daemon's answer never precedes it.
                    eprintln!("gateway-ticket-refresh-sent");
                    gateway.send(GatewayCommand::RefreshWorkspaceTicket(next.ticket));
                }
                Err(error) => eprintln!("gateway-ticket-refresh-refused reason={error}"),
            },
            _ = terminate.recv() => break,
            _ = interrupt.recv() => break,
        }
    }
    stop.cancel();
    serving.await?;
    Ok(())
}

/// Reads the link's outputs for the life of the process: names each link event on stderr,
/// tells the launcher the daemon's first answer to the ticket, and hands every output on to
/// the session source.
async fn hand_on_outputs(
    mut outputs: GatewayOutputs,
    to_source: mpsc::UnboundedSender<GatewayOutput>,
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
        if to_source.send(output).is_err() {
            return;
        }
    }
}
