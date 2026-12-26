//! The one page read an attached session has on its way to the gateway.
//!
//! The attachment holds the sending half. Taking another page, or dropping the attachment,
//! drops it, which ends the reader's wait and with it the request's future and stream.
use crate::{SwitchboardTransport, opencode_transport::Attachment};
use agentstudio_gateway_contract::session_read_wire::{ReadPageArguments, ReadPageReply};
use agstui_driving_core::{BackendError, METADATA_CALL_BUDGET, run_with_budget};
use agstui_projection::PageTicket;
use std::convert::Infallible;
use tokio::sync::oneshot;

/// Why a page is on its way, which decides whether an older page may take its place.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PagePurpose {
    /// The messages on screen: their newest page, or the page before them.
    Transcript,
    /// A move to another place in the session. Any other move ends it.
    Jump,
}

pub(crate) struct PageOnItsWay {
    purpose: PagePurpose,
    _wanted: oneshot::Sender<Infallible>,
}

/// A page read to send. It is answered, or no longer wanted.
pub(crate) struct PageRequest {
    pub ticket: PageTicket,
    pub args: ReadPageArguments,
    unwanted: oneshot::Receiver<Infallible>,
}

impl Attachment {
    /// Makes this the page on its way. The one before it, if any, ends.
    pub(crate) fn send_page(
        &mut self,
        (ticket, args): (PageTicket, ReadPageArguments),
        purpose: PagePurpose,
    ) -> PageRequest {
        let (wanted, unwanted) = oneshot::channel();
        self.page_on_its_way = Some(PageOnItsWay {
            purpose,
            _wanted: wanted,
        });
        PageRequest {
            ticket,
            args,
            unwanted,
        }
    }

    /// Ends the page on its way: the reader no longer wants it.
    pub(crate) fn abandon_page(&mut self) {
        if let Some(ticket) = self.projection.in_flight().cloned() {
            self.projection.cancel_in_flight(ticket);
        }
        self.page_on_its_way = None;
    }

    /// Ends a jump on its way, since the reader moved on from where it started.
    pub(crate) fn abandon_jump(&mut self) {
        if self
            .page_on_its_way
            .as_ref()
            .is_some_and(|page| page.purpose == PagePurpose::Jump)
        {
            self.abandon_page();
        }
    }

    /// The projection drops a page that live events overtook. Its read ends too.
    pub(crate) fn release_settled_page(&mut self) {
        if self.projection.in_flight().is_none() {
            self.page_on_its_way = None;
        }
    }
}

/// Retires the projection's ticket when the read ends without publishing.
pub(crate) struct PendingRead<'a> {
    transport: &'a SwitchboardTransport,
    pub ticket: PageTicket,
}
impl Drop for PendingRead<'_> {
    fn drop(&mut self) {
        if let Some(a) = self.transport.lock().attachment.as_mut() {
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
