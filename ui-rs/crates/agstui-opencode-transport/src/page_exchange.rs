//! One page read at the gateway: answered, or dropped once nobody wants it.
use crate::{SwitchboardTransport, page_in_flight::PageRequest};
use agentstudio_gateway_contract::session_read_wire::ReadPageReply;
use agstui_driving_core::{BackendError, METADATA_CALL_BUDGET, run_with_budget};
use agstui_projection::PageTicket;

/// Retires the projection's ticket when the read ends without publishing.
pub(crate) struct PendingRead<'a> {
    transport: &'a SwitchboardTransport,
    pub ticket: PageTicket,
}
impl Drop for PendingRead<'_> {
    fn drop(&mut self) {
        if let Some(a) = self.transport.lock().attachment.as_mut() {
            a.take_walk(&self.ticket);
            a.projection.cancel_in_flight(self.ticket.clone());
            a.release_settled_page();
        }
    }
}

impl SwitchboardTransport {
    /// Asks the gateway for a page. `None` once nobody wants it, with the request dropped.
    pub(crate) async fn exchange_page(
        &self,
        request: PageRequest,
    ) -> Option<(PendingRead<'_>, Result<ReadPageReply, BackendError>)> {
        let PageRequest {
            ticket,
            args,
            unwanted,
        } = request;
        let pending = PendingRead {
            transport: self,
            ticket,
        };
        tokio::select! {
            biased;
            _ = unwanted => None,
            answer = run_with_budget(
                self.clock.as_ref(),
                METADATA_CALL_BUDGET,
                self.backend.read_page(args),
            ) => Some((pending, answer)),
        }
    }
}
