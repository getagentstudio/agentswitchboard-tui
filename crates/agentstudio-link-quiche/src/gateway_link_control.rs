//! The gateway link's control stream and its introduction (R40;
//! pq-cryptography R4, R5): the hello's answer, the workspace ticket the
//! connection presents once the daemon accepted its hello and proved its
//! key, the daemon's verdict on it, and the cut when the connection's pinned
//! identity stops being current. Reads start only once the ticket is
//! accepted. A child of `gateway_link`, so it works on the link's own state.

use agentstudio_link_core::PeerIdentityNotCurrent;
use agentstudio_link_wire::{ConnectionNumber, LinkFrame, LinkMessage, WorkspaceTicketBytes};

use super::{GatewayLink, GatewayStream, HelloState};
use crate::shim_messages::GatewayOutput;
use crate::tls_pin_hook::{HandshakeProof, PresentationRefusal};

/// Where one connection's workspace ticket stands.
#[derive(Debug)]
pub(super) enum TicketPresentation {
    /// A connection dialled without introduction (M3's direct link): reads
    /// start once the hello is accepted.
    NotRequired,
    /// Presented once the hello is accepted.
    Waiting(WorkspaceTicketBytes),
    /// Sent; reads wait for the daemon's verdict.
    Presented,
    Accepted,
    Refused,
}

impl TicketPresentation {
    fn admits_reads(&self) -> bool {
        matches!(self, Self::NotRequired | Self::Accepted)
    }
}

impl GatewayLink {
    /// Dial the next connection, which presents `ticket` after its hello.
    pub fn dial_presenting(&mut self, ticket: WorkspaceTicketBytes) -> Option<ConnectionNumber> {
        let number = self.dial()?;
        self.dialling_ticket = Some((number, ticket));
        self.stats.introduced_dials += 1;
        Some(number)
    }

    /// The ticket state a newly established connection starts in.
    pub(super) fn ticket_for(&mut self, number: ConnectionNumber) -> TicketPresentation {
        match self.dialling_ticket.take() {
            Some((dialled, ticket)) if dialled == number => TicketPresentation::Waiting(ticket),
            _ => TicketPresentation::NotRequired,
        }
    }

    /// Page and follow streams open only on a connection whose hello was
    /// accepted and whose ticket, if it presents one, was accepted.
    pub(super) fn reads_admitted(&self, number: ConnectionNumber) -> bool {
        self.connections.get(&number).is_some_and(|streams| {
            streams.hello == HelloState::Accepted && streams.ticket.admits_reads()
        })
    }

    fn control_stream(&self, number: ConnectionNumber) -> Option<u64> {
        self.connections.get(&number).and_then(|streams| {
            streams
                .streams
                .iter()
                .find_map(|(id, stream)| matches!(stream, GatewayStream::Control(_)).then_some(*id))
        })
    }

    pub(super) fn control_frame(&mut self, number: ConnectionNumber, frame: LinkFrame) {
        if frame.connection != number
            || (frame.version != self.version
                && !matches!(frame.message, LinkMessage::ControlRefused(_)))
        {
            self.stats.stale_frames_dropped += 1;
            return;
        }
        let (output, present) = {
            let Some(streams) = self.connections.get_mut(&number) else {
                return;
            };
            // The screen hears the hello's answer once per connection: a
            // repeat from the daemon changes nothing and queues nothing (R14).
            match (frame.message, streams.hello) {
                (LinkMessage::HelloAccepted, HelloState::Sent) => {
                    streams.hello = HelloState::Accepted;
                    let present = match std::mem::replace(
                        &mut streams.ticket,
                        TicketPresentation::NotRequired,
                    ) {
                        TicketPresentation::Waiting(ticket) => {
                            streams.ticket = TicketPresentation::Presented;
                            Some(ticket)
                        }
                        other => {
                            streams.ticket = other;
                            None
                        }
                    };
                    (
                        Some(GatewayOutput::HelloAccepted { connection: number }),
                        present,
                    )
                }
                (LinkMessage::ControlRefused(refusal), HelloState::Sent | HelloState::Accepted) => {
                    streams.hello = HelloState::Refused;
                    (Some(GatewayOutput::ControlRefused(refusal)), None)
                }
                (
                    LinkMessage::WorkspaceTicketAccepted { grant_generation },
                    HelloState::Accepted,
                ) if !matches!(streams.ticket, TicketPresentation::NotRequired) => {
                    streams.ticket = TicketPresentation::Accepted;
                    (
                        Some(GatewayOutput::WorkspaceTicketAccepted {
                            connection: number,
                            grant_generation,
                        }),
                        None,
                    )
                }
                (LinkMessage::WorkspaceTicketRefused(reason), HelloState::Accepted)
                    if !matches!(streams.ticket, TicketPresentation::NotRequired) =>
                {
                    // A refused refresh leaves the grant already accepted
                    // in place; a refused first ticket admits no read.
                    if matches!(streams.ticket, TicketPresentation::Presented) {
                        streams.ticket = TicketPresentation::Refused;
                    }
                    (
                        Some(GatewayOutput::WorkspaceTicketRefused {
                            connection: number,
                            reason,
                        }),
                        None,
                    )
                }
                _ => (None, None),
            }
        };
        if let Some(ticket) = present {
            self.present(number, ticket);
        }
        if let Some(output) = output {
            self.emit(output);
        }
    }

    fn present(&mut self, number: ConnectionNumber, ticket: WorkspaceTicketBytes) {
        if let Some(control) = self.control_stream(number) {
            self.queue_frames(
                number,
                control,
                &[LinkMessage::PresentWorkspaceTicket(ticket)],
                false,
            );
        }
    }

    /// Presents a refreshed ticket: at once once the hello is accepted, or
    /// in place of the one still waiting for it.
    pub(super) fn refresh_ticket(
        &mut self,
        number: ConnectionNumber,
        ticket: WorkspaceTicketBytes,
    ) {
        let Some(streams) = self.connections.get_mut(&number) else {
            return;
        };
        if streams.hello != HelloState::Accepted {
            streams.ticket = TicketPresentation::Waiting(ticket);
            return;
        }
        if matches!(
            streams.ticket,
            TicketPresentation::NotRequired | TicketPresentation::Refused
        ) {
            streams.ticket = TicketPresentation::Presented;
        }
        self.present(number, ticket);
    }

    /// The introduced connection's far end proved the pinned key.
    pub fn peer_proved(&mut self, number: ConnectionNumber, proof: HandshakeProof) {
        self.emit(GatewayOutput::PeerProved {
            connection: number,
            proof,
        });
    }

    /// The presentation gate refused the connection before it was
    /// established: the dial failed, and nothing was sent on it.
    pub fn introduction_refused(&mut self, number: ConnectionNumber, refusal: PresentationRefusal) {
        self.dial_failed(number);
        if self
            .dialling_ticket
            .as_ref()
            .is_some_and(|(dialled, _)| *dialled == number)
        {
            self.dialling_ticket = None;
        }
        self.emit(GatewayOutput::IntroductionRefused {
            connection: number,
            refusal,
        });
    }

    /// The connection's pinned identity stopped being current: it stops
    /// admitting reads, nothing more it delivers is shown, and it is retired
    /// so the binding closes it.
    pub fn identity_not_current(
        &mut self,
        number: ConnectionNumber,
        reason: PeerIdentityNotCurrent,
    ) {
        if self.connection.current() != Some(number) {
            return;
        }
        self.emit(GatewayOutput::PeerIdentityNotCurrent {
            connection: number,
            reason,
        });
        self.lost(number);
    }
}
