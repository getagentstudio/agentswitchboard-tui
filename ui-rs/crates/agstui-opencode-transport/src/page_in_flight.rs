//! The one page read an attached session has on its way to the gateway.
//!
//! The attachment holds the sending half. Taking another page, or dropping the attachment,
//! drops it, which ends the reader's wait and with it the request's future and stream.
use crate::first_window::FirstPageWalk;
use agentstudio_gateway_contract::session_read_wire::ReadPageArguments;
use agstui_projection::PageTicket;
use std::convert::Infallible;
use tokio::sync::oneshot;

/// Why a page is on its way, which decides whether an older page may take its place.
pub(crate) enum PagePurpose {
    /// The messages on screen: their newest page, or the page before them.
    Transcript,
    /// A move to a search hit. Any other move ends it.
    Jump,
    /// A move to the first page, with the window it fills on the way there.
    FirstPage(Box<FirstPageWalk>),
}

pub(crate) struct PageOnItsWay {
    pub purpose: PagePurpose,
    _wanted: oneshot::Sender<Infallible>,
}

/// A page read to send. It is answered, or no longer wanted.
pub(crate) struct PageRequest {
    pub ticket: PageTicket,
    pub args: ReadPageArguments,
    pub unwanted: oneshot::Receiver<Infallible>,
}

impl PageRequest {
    /// The read, and the half its owner keeps for as long as it wants the answer.
    pub fn new(
        (ticket, args): (PageTicket, ReadPageArguments),
        purpose: PagePurpose,
    ) -> (Self, PageOnItsWay) {
        let (wanted, unwanted) = oneshot::channel();
        let request = Self {
            ticket,
            args,
            unwanted,
        };
        let on_its_way = PageOnItsWay {
            purpose,
            _wanted: wanted,
        };
        (request, on_its_way)
    }
}
