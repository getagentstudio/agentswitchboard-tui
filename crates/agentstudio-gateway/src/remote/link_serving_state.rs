//! Whether the link source may put a new ask on the link. A lost link answers nothing until a
//! newer connection admits reads again, so an ask made meanwhile fails at once instead of
//! waiting for an answer that never comes.

use agentstudio_link_quiche::GatewayOutput;
use agentstudio_link_wire::ConnectionNumber;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LinkServing {
    /// Asks go on the link: before any loss, or once a newer connection's ticket is accepted.
    #[default]
    Serving,
    /// This connection was lost and no newer one has admitted reads.
    Lost(ConnectionNumber),
    /// The link's outputs ended: nothing will ever answer.
    Gone,
}

impl LinkServing {
    /// The state after the link handed on `output`.
    pub(crate) fn after(self, output: &GatewayOutput) -> Self {
        match (self, output) {
            (Self::Gone, _) => Self::Gone,
            (_, GatewayOutput::ConnectionLost { connection }) => Self::Lost(*connection),
            (Self::Lost(lost), GatewayOutput::WorkspaceTicketAccepted { connection, .. })
                if *connection > lost =>
            {
                Self::Serving
            }
            (serving, _) => serving,
        }
    }
}
