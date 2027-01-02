//! One machine's link as the desktop runs it: its first introduced dial and ticket answer,
//! then the tasks that hand on its outputs, dial it again and keep its ticket fresh.
use super::central_person_link::PersonLinkError;
use super::gateway_link_reconnector::{
    LinkLifecycleEvent, ReconnectPorts, ReconnectTicketSource, TICKET_ANSWER_LIMIT,
    run_link_reconnector,
};
use super::link_session_addresses::LinkSessionAddresses;
use super::link_session_source::LinkSessionSource;
use super::person_link_ticket_refresh::{TicketScope, keep_ticket_fresh};
use crate::desktop_link_dialer::{QuicheLinkDialer, QuichePeerDirectoryAdapter};
use agentstudio_gateway_core::ports::{
    central_endpoint::CentralEndpointTarget,
    diagnostic_sink::DiagnosticSink,
    link_dialer::{LinkDialError, LinkDialer},
};
use agentstudio_gateway_core::remote::central_person_link::CentralPersonLinkClient;
use agentstudio_gateway_core::remote::login_pause::LoginPauseCoordinator;
use agentstudio_gateway_core::remote::person_link_ticket_refresh::{
    RenewalEvent, RenewalLink, RenewalRole,
};
use agentstudio_link_quiche::{
    GatewayCommand, GatewayHandle, GatewayOutput, GatewayOutputs, LinkClock, NegativeControls,
};
use agentstudio_link_wire::{ConnectionNumber, WorkspaceTicketBytes};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};
use workspace_capability_ticket::MachineId;

const HANDOFF_QUEUE_CAPACITY: usize = 64;

/// A spawned task, stopped when its owner lets go of it.
pub(crate) struct OwnedTask(pub(crate) tokio::task::JoinHandle<()>);

impl Drop for OwnedTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Why a machine's link did not open.
#[derive(Debug, thiserror::Error)]
pub enum MachineLinkRefusal {
    #[error("daemon requires an older wire version")]
    Legacy,
    #[error("the machine id is not one a ticket names")]
    MachineId,
    #[error("Central issued no workspace ticket: {0}")]
    NoTicket(#[from] PersonLinkError),
    #[error(transparent)]
    Dial(#[from] LinkDialError),
    #[error("the daemon refused the workspace ticket")]
    TicketRefused,
    #[error("the daemon never answered the workspace ticket")]
    TicketUnanswered,
}

/// The daemon's first answer to the presented ticket.
enum TicketAnswer {
    Legacy,
    Accepted,
    Refused(String),
}

/// Leaves the link's connection when dropped: its transport task would keep it open.
pub(crate) struct OpenConnection(GatewayHandle);

impl Drop for OpenConnection {
    fn drop(&mut self) {
        self.0.send(GatewayCommand::AbandonConnection);
    }
}

/// A machine's link whose daemon proved its identity and accepted the ticket.
pub(crate) struct OpenedMachineLink {
    pub(crate) gateway: GatewayHandle,
    /// The connection admitting reads and commands.
    pub(crate) connection: ConnectionNumber,
    pub(crate) outputs: mpsc::Receiver<GatewayOutput>,
    pub(crate) redial: MachineRedial,
    pub(crate) renewal: RenewalLink,
    pub(crate) refresh_now: mpsc::Sender<()>,
    pub(crate) refresh_requests: mpsc::Receiver<()>,
    /// Before the connection, so leaving that is not told as a loss.
    pub(crate) handoff: OwnedTask,
    pub(crate) open_connection: OpenConnection,
}

/// What the reconnector takes over once the link is open.
pub(crate) struct MachineRedial {
    machine_id: MachineId,
    connection: ConnectionNumber,
    dialer: Arc<QuicheLinkDialer>,
    clock: Arc<dyn LinkClock>,
    lifecycle: mpsc::UnboundedReceiver<LinkLifecycleEvent>,
}

/// Dials `machine_id` by its record in `directory` and waits for its daemon to accept `ticket`.
pub(crate) async fn open_machine_link(
    machine_id: MachineId,
    ticket: WorkspaceTicketBytes,
    directory: QuichePeerDirectoryAdapter,
    clock: Arc<dyn LinkClock>,
) -> Result<OpenedMachineLink, MachineLinkRefusal> {
    negotiate_machine_link(|version| {
        open_version(
            machine_id,
            ticket.clone(),
            directory.clone(),
            clock.clone(),
            version,
        )
    })
    .await
}

async fn negotiate_machine_link<T, F: Future<Output = Result<T, MachineLinkRefusal>>>(
    mut dial: impl FnMut(agentstudio_link_wire::WireVersion) -> F,
) -> Result<T, MachineLinkRefusal> {
    let mut version = agentstudio_link_wire::CURRENT_WIRE_VERSION;
    loop {
        match dial(version).await {
            Err(MachineLinkRefusal::Legacy) if version.0 > 1 => version.0 -= 1,
            answer => return answer,
        }
    }
}
async fn open_version(
    machine_id: MachineId,
    ticket: WorkspaceTicketBytes,
    directory: QuichePeerDirectoryAdapter,
    clock: Arc<dyn LinkClock>,
    version: agentstudio_link_wire::WireVersion,
) -> Result<OpenedMachineLink, MachineLinkRefusal> {
    let (gateway, link_outputs) = GatewayHandle::new(clock.clone(), NegativeControls::none());
    gateway.set_wire_version(version);
    let open_connection = OpenConnection(gateway.clone());
    let (first_answer, answered) = oneshot::channel();
    let (to_source, outputs) = mpsc::channel(HANDOFF_QUEUE_CAPACITY);
    let (events, lifecycle) = mpsc::unbounded_channel();
    let (renew, answers) = mpsc::unbounded_channel();
    let (refresh_now, refresh_requests) = mpsc::channel(1);
    let handoff = OwnedTask(tokio::spawn(hand_on_outputs(
        link_outputs,
        to_source,
        first_answer,
        events,
        renew,
        RefreshWake {
            sender: refresh_now.clone(),
            clock: clock.clone(),
            next: None,
        },
    )));
    let dialer = Arc::new(QuicheLinkDialer {
        gateway: gateway.clone(),
        directory,
    });
    let connection = match dialer.dial_introduced(machine_id, ticket).await {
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
        Some(TicketAnswer::Legacy) => return Err(MachineLinkRefusal::Legacy),
        Some(TicketAnswer::Accepted) => {}
        Some(TicketAnswer::Refused(reason)) => {
            eprintln!("gateway-link-refused stage=ticket reason={reason}");
            return Err(MachineLinkRefusal::TicketRefused);
        }
        None => {
            eprintln!("gateway-link-refused stage=ticket reason=no-answer");
            return Err(MachineLinkRefusal::TicketUnanswered);
        }
    }
    let sender = gateway.clone();
    Ok(OpenedMachineLink {
        refresh_now,
        refresh_requests,
        renewal: RenewalLink {
            initial_connection: connection,
            login_pause: Arc::new(LoginPauseCoordinator::new()),
            role: RenewalRole::Primary,
            events: answers,
            present: Box::new(move |ticket| {
                sender.send(GatewayCommand::RefreshWorkspaceTicket(ticket))
            }),
        },
        gateway,
        connection,
        outputs,
        redial: MachineRedial {
            machine_id,
            connection,
            dialer,
            clock,
            lifecycle,
        },
        handoff,
        open_connection,
    })
}

impl MachineRedial {
    /// Dials again after each loss, with a new ticket from `tickets`, sharing
    /// `login_pause` with online ticket renewal, the marker watcher, and SIGHUP.
    pub(crate) fn keep_connected<T: CentralEndpointTarget>(
        self,
        tickets: ReconnectTicketSource<T>,
        diagnostics: Arc<dyn DiagnosticSink>,
        login_pause: Arc<LoginPauseCoordinator>,
    ) -> OwnedTask {
        OwnedTask(tokio::spawn(run_link_reconnector(
            ReconnectPorts {
                gateway: self.dialer,
                clock: self.clock,
                diagnostics,
                login_pause,
            },
            self.machine_id,
            tickets,
            self.connection,
            self.lifecycle,
        )))
    }
}

/// Presents a new ticket on `gateway`'s live connection before each one expires.
#[expect(
    clippy::too_many_arguments,
    reason = "wires explicit handles into keep_ticket_fresh without a service locator"
)]
pub(crate) fn keep_link_ticket_fresh<T: CentralEndpointTarget>(
    mut renewal: RenewalLink,
    client: Arc<CentralPersonLinkClient<T>>,
    diagnostics: Arc<dyn DiagnosticSink>,
    clock: Arc<dyn LinkClock>,
    scope: TicketScope,
    first_expires_at_ms: u64,
    refresh_now: mpsc::Receiver<()>,
    login_pause: Arc<LoginPauseCoordinator>,
) -> OwnedTask {
    renewal.login_pause = login_pause;
    OwnedTask(tokio::spawn(keep_ticket_fresh(
        client,
        diagnostics,
        clock,
        scope,
        first_expires_at_ms,
        refresh_now,
        renewal,
    )))
}

/// The link's session source, reading and driving on `connection` from the start.
pub(crate) fn link_session_source(
    gateway: GatewayHandle,
    connection: ConnectionNumber,
    outputs: impl futures_util::Stream<Item = GatewayOutput> + Send + 'static,
    addresses: Arc<dyn LinkSessionAddresses>,
    clock: Arc<dyn LinkClock>,
) -> LinkSessionSource {
    let version = gateway.wire_version();
    LinkSessionSource::new(
        Arc::new(move |command| gateway.send(command)),
        outputs,
        addresses,
    )
    .with_wire_version(version)
    .with_command_driving(clock, Some(connection))
}

/// Reads the link's outputs for as long as the link is held: names each link event on stderr,
/// tells the launcher the daemon's first answer to the ticket, and hands every output on to
/// the session source.
async fn hand_on_outputs(
    mut outputs: GatewayOutputs,
    to_source: mpsc::Sender<GatewayOutput>,
    first_answer: oneshot::Sender<TicketAnswer>,
    events: mpsc::UnboundedSender<LinkLifecycleEvent>,
    renewal: mpsc::UnboundedSender<RenewalEvent>,
    mut refresh: RefreshWake,
) {
    let mut first_answer = Some(first_answer);
    let mut admitted = None;
    while let Some(output) = outputs.recv().await {
        if let Some(connection) = admitted {
            refresh.observe(connection, &output);
        }
        let feedback = match &output {
            GatewayOutput::WorkspaceTicketAccepted { connection, .. }
                if admitted == Some(*connection) =>
            {
                Some(RenewalEvent::Answer(Ok(())))
            }
            GatewayOutput::WorkspaceTicketAccepted { connection, .. } => {
                admitted = Some(*connection);
                first_answer
                    .is_none()
                    .then_some(RenewalEvent::Online(*connection))
            }
            GatewayOutput::WorkspaceTicketRefused { connection, reason }
                if admitted == Some(*connection) =>
            {
                Some(RenewalEvent::Answer(Err(*reason)))
            }
            GatewayOutput::ConnectionLost { connection } if admitted == Some(*connection) => {
                admitted = None;
                Some(RenewalEvent::Offline)
            }
            _ => None,
        };
        if let Some(answer) = feedback {
            let _ = renewal.send(answer);
        }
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
        let answer = first_ticket_answer(&output);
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

fn first_ticket_answer(output: &GatewayOutput) -> Option<TicketAnswer> {
    match output {
        GatewayOutput::ControlRefused(
            agentstudio_link_wire::ControlRefusal::UnsupportedVersion {
                offered: 2 | 3,
                served: 1 | 2,
            },
        ) => Some(TicketAnswer::Legacy),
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
    }
}

/// One coalescing wake per admitted connection and retry interval. The
/// handoff still forwards every terminal output to its original consumer.
struct RefreshWake {
    sender: mpsc::Sender<()>,
    clock: Arc<dyn LinkClock>,
    next: Option<(ConnectionNumber, agentstudio_link_core::LinkInstant)>,
}
impl RefreshWake {
    fn observe(&mut self, connection: ConnectionNumber, output: &GatewayOutput) {
        // A session refusal can mean scope loss or revocation, not a stale ticket.
        let GatewayOutput::WorkspaceTicketRefused {
            connection: current,
            reason: agentstudio_link_wire::TicketRefusalReason::AuthorityUnavailable,
        } = output
        else {
            return;
        };
        if *current != connection {
            return;
        }
        let now = self.clock.now();
        if self
            .next
            .is_some_and(|(owner, due)| owner == connection && now < due)
        {
            return;
        }
        if self.sender.try_send(()).is_ok() {
            self.next = Some((
                connection,
                now.after(super::person_link_ticket_refresh::RETRY_AFTER),
            ));
        }
    }
}

#[cfg(test)]
#[path = "machine_link_tasks_test.rs"]
mod tests;

#[cfg(test)]
#[path = "machine_link_tasks_pause_test.rs"]
mod pause_tests;
