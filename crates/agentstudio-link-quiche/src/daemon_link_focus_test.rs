//! A switch re-ranks the streams already open (D14): the daemon link, fed the
//! gateway's frames through a transport that records every urgency it is
//! given, re-sets each open page stream's urgency on a newer switch, and the
//! wrong build that ranks streams once at open leaves them as they opened.

use std::collections::{BTreeMap, VecDeque};

use agentstudio_link_wire::{
    ApplicationTag, CURRENT_WIRE_VERSION, ConnectionNumber, EventNumber, LinkFrame, LinkMessage,
    OfferClass, PageQuery, PageRange, PageRequest, RequestId, RouterFrame, ScreenFocus, SessionRef,
    StreamHeader, StreamKind, SwitchNumber, encode_link_frame,
};

use super::super::DaemonLink;
use crate::daemon_source::{ScriptedSource, SourceEvent, SourcePage};
use crate::link_transport::{LinkTransport, TransportError};
use crate::negative_controls::NegativeControls;

const CONTROL: u64 = 0;
const PAGE_A: u64 = 4;
const PAGE_B: u64 = 8;

/// Hands the daemon the gateway's bytes and records each urgency set.
#[derive(Default)]
struct RecordingTransport {
    inbound: BTreeMap<u64, VecDeque<u8>>,
    urgencies: Vec<(u64, u8)>,
}

impl RecordingTransport {
    fn deliver(&mut self, stream_id: u64, message: LinkMessage) {
        let frame = LinkFrame {
            version: CURRENT_WIRE_VERSION,
            connection: ConnectionNumber(1),
            message,
        };
        self.inbound
            .entry(stream_id)
            .or_default()
            .extend(encode_link_frame(&frame).unwrap());
    }

    fn open(&mut self, stream_id: u64, kind: StreamKind) {
        self.deliver(
            stream_id,
            LinkMessage::StreamOpen(StreamHeader {
                application: ApplicationTag::Sessions,
                kind,
            }),
        );
    }

    /// The last urgency set on `stream_id`, if any.
    fn urgency_of(&self, stream_id: u64) -> Option<u8> {
        self.urgencies
            .iter()
            .rev()
            .find(|(stream, _)| *stream == stream_id)
            .map(|(_, urgency)| *urgency)
    }
}

impl LinkTransport for RecordingTransport {
    fn is_server(&self) -> bool {
        true
    }

    fn peer_streams_left(&self) -> u64 {
        100
    }

    fn stream_send(&mut self, _: u64, bytes: &[u8], _: bool) -> Result<usize, TransportError> {
        Ok(bytes.len())
    }

    fn stream_recv(
        &mut self,
        stream_id: u64,
        out: &mut [u8],
    ) -> Result<(usize, bool), TransportError> {
        let inbound = self
            .inbound
            .get_mut(&stream_id)
            .ok_or(TransportError::Done)?;
        if inbound.is_empty() {
            return Err(TransportError::Done);
        }
        let taken = out.len().min(inbound.len());
        for (slot, byte) in out.iter_mut().zip(inbound.drain(..taken)) {
            *slot = byte;
        }
        Ok((taken, false))
    }

    fn readable(&mut self) -> Vec<u64> {
        self.inbound
            .iter()
            .filter(|(_, bytes)| !bytes.is_empty())
            .map(|(stream_id, _)| *stream_id)
            .collect()
    }

    fn stream_capacity(&mut self, _: u64) -> Result<usize, TransportError> {
        Ok(0)
    }

    fn set_urgency(&mut self, stream_id: u64, urgency: u8) {
        self.urgencies.push((stream_id, urgency));
    }

    fn shutdown_read(&mut self, _: u64) {}

    fn reset_write(&mut self, _: u64) {}

    fn stream_gone(&self, _: u64) -> bool {
        false
    }
}

/// Answers every page with one item, so each page stream stays open with
/// bytes waiting (the transport above never has room to write).
struct OneItemPages;

impl ScriptedSource for OneItemPages {
    fn read_page(&mut self, _: &PageRequest) -> SourcePage {
        SourcePage::whole(vec![RouterFrame::new(vec![7; 64]).unwrap()], 1)
    }

    fn cancel_read(&mut self, _: RequestId) {}

    fn follow_from(&mut self, _: &SessionRef, _: EventNumber) -> Vec<SourceEvent> {
        Vec::new()
    }
}

fn focus(number: u64, session_id: &str) -> ScreenFocus {
    ScreenFocus {
        switch_number: SwitchNumber(number),
        session: SessionRef {
            session_id: session_id.to_owned(),
            history: 1,
        },
    }
}

fn page_request(request: u64, session_id: &str, screen: ScreenFocus) -> LinkMessage {
    LinkMessage::PageRequest(PageRequest {
        request_id: RequestId(request),
        session: SessionRef {
            session_id: session_id.to_owned(),
            history: 1,
        },
        query: PageQuery::History {
            range: PageRange::Newest { max_items: 20 },
        },
        focus: screen,
    })
}

/// A's page asked while A is on the screen, then a background read of B,
/// then a switch to B: the urgency each page stream ends with.
fn urgencies_after_a_switch(controls: NegativeControls) -> (Option<u8>, Option<u8>) {
    let mut link = DaemonLink::new(controls);
    let mut transport = RecordingTransport::default();
    let mut source = OneItemPages;
    transport.open(CONTROL, StreamKind::Control);
    transport.deliver(CONTROL, LinkMessage::Hello);
    transport.open(PAGE_A, StreamKind::Page);
    transport.deliver(PAGE_A, page_request(1, "a", focus(1, "a")));
    transport.open(PAGE_B, StreamKind::Page);
    transport.deliver(PAGE_B, page_request(2, "b", focus(1, "a")));
    link.read(&mut transport, &mut source);
    transport.deliver(CONTROL, LinkMessage::Switch(focus(2, "b")));
    link.read(&mut transport, &mut source);
    assert_eq!(link.stats().applied_switch, Some(2));
    (transport.urgency_of(PAGE_A), transport.urgency_of(PAGE_B))
}

#[test]
fn a_switch_gives_the_open_streams_the_urgency_of_their_new_rank() {
    // Act
    let (old_page, new_page) = urgencies_after_a_switch(NegativeControls::none());

    // Assert
    assert_eq!(old_page, Some(OfferClass::Background.quiche_urgency()));
    assert_eq!(new_page, Some(OfferClass::OnScreen.quiche_urgency()));
}

#[test]
fn the_build_that_ranks_streams_once_leaves_them_as_they_opened() {
    // Arrange
    let controls = NegativeControls {
        rank_streams_once_at_open: true,
        ..NegativeControls::none()
    };

    // Act
    let (old_page, new_page) = urgencies_after_a_switch(controls);

    // Assert: only with `test-support` can a build rank once; a product
    // build re-ranks whatever it is asked.
    if cfg!(feature = "test-support") {
        assert_eq!(old_page, Some(OfferClass::OnScreen.quiche_urgency()));
        assert_eq!(new_page, Some(OfferClass::Background.quiche_urgency()));
    } else {
        assert_eq!(old_page, Some(OfferClass::Background.quiche_urgency()));
        assert_eq!(new_page, Some(OfferClass::OnScreen.quiche_urgency()));
    }
}
