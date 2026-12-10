//! The V5 gateway-pages campaign's model: an independent oracle written from
//! the rules (what each request is, the room ledger, the abandoned streams),
//! the real connection and page machines it is compared with, and the
//! campaign's required reach. Every reach label is marked after the
//! assertion that decides its step, so a marked label means the deciding
//! check ran and passed.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use agentstudio_link_core::{
    ConnectionMachine, LinkInstant, PAGE_ROOM_BYTES, PageEffect, PageKind, PageTable, StartRefusal,
    StreamRef,
};
use agentstudio_link_wire::wire_limits::{
    PAGE_ABANDONING_SLOTS, PAGE_DEADLINE, PAGE_READING_SLOTS, RELEASE_TIME,
};
use agentstudio_link_wire::{
    CheckedPage, ConnectionNumber, PageEnd, PageFailureReason, PageRefusalReason, RequestId,
    RouterFrame, RouterReply,
};
use agentstudio_test_support::ReachTracker;
use hegel::TestCase;
use hegel::generators as gs;

pub(crate) const DEADLINE_MS: u64 = duration_millis(PAGE_DEADLINE);
pub(crate) const RELEASE_MS: u64 = duration_millis(RELEASE_TIME);

/// A contract duration in whole milliseconds; both are seconds long.
const fn duration_millis(duration: std::time::Duration) -> u64 {
    duration.as_secs() * 1_000 + duration.subsec_millis() as u64
}

/// Every branch the campaign must reach, each marked only after its
/// deciding assertion passed.
pub(crate) const GATEWAY_PAGE_REACH: &[&str] = &[
    "reach: dial",
    "reach: connected",
    "reach: connection event refused without change",
    "reach: connection lost with pages",
    "reach: connection lost with a checked page waiting",
    "reach: old connection data dropped",
    "reach: newer search cancels older",
    "reach: a replayed number is refused silently",
    "reach: read started while three streams abandoning",
    "reach: read refused: no reading place",
    "reach: read refused: no stream number",
    "reach: abandoning places all claimed refuse a new read",
    "reach: page refusal without mutation",
    "reach: a finish refused as not admitted ends the page unshown",
    "reach: a finish refused as an unknown session ends the page unshown",
    "reach: a finish refused as a bad request ends the page unshown",
    "reach: a finish refused as ticket required ends the page unshown",
    "reach: a finish refused as identity not current ends the page unshown",
    "reach: an expired finish ends the page unshown",
    "reach: a bad frame finish fails the page unshown",
    "reach: page handed on whole",
    "reach: a checked page's turn at its deadline ends it unshown",
    "reach: cancel while reading",
    "reach: cancel during hand-over",
    "reach: cancel after the end has no effect",
    "reach: hand-over then a late cancel",
    "reach: request failed at its deadline",
    "reach: six stuck abandoned streams",
];

/// The reach label of each named ending a finished stream can carry, one per
/// variant, so a generator that stops drawing any one of them fails the
/// campaign. Any other ending never comes from a finished stream.
pub(crate) fn finished_ending_label(end: &PageEnd) -> &'static str {
    match end {
        PageEnd::Refused {
            reason: PageRefusalReason::NotAdmitted,
        } => "reach: a finish refused as not admitted ends the page unshown",
        PageEnd::Refused {
            reason: PageRefusalReason::UnknownSession,
        } => "reach: a finish refused as an unknown session ends the page unshown",
        PageEnd::Refused {
            reason: PageRefusalReason::BadRequest,
        } => "reach: a finish refused as a bad request ends the page unshown",
        PageEnd::Refused {
            reason: PageRefusalReason::TicketRequired,
        } => "reach: a finish refused as ticket required ends the page unshown",
        PageEnd::Refused {
            reason: PageRefusalReason::IdentityNotCurrent,
        } => "reach: a finish refused as identity not current ends the page unshown",
        PageEnd::Expired => "reach: an expired finish ends the page unshown",
        PageEnd::Failed {
            reason: PageFailureReason::BadFrame,
        } => "reach: a bad frame finish fails the page unshown",
        PageEnd::Whole { .. }
        | PageEnd::Answered { .. }
        | PageEnd::Cancelled
        | PageEnd::Failed { .. } => {
            panic!("a finished stream never ends as {end:?}")
        }
    }
}

/// What the rules say a request is, written without reference to PageState.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Expected {
    Waiting,
    Reading {
        stream: (u64, u64),
    },
    /// Read whole and checked on this connection, waiting to be handed on.
    Checked {
        connection: u64,
    },
    Shown,
    Ended,
}

impl Expected {
    /// Reading and handing over each hold one whole body of room.
    pub(crate) fn holds_room(self) -> bool {
        matches!(self, Expected::Reading { .. } | Expected::Checked { .. })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ExpectedRequest {
    pub(crate) asked_at: u64,
    pub(crate) search: bool,
    pub(crate) status: Expected,
    /// The page its stream finished with: what must be handed on, byte for
    /// byte, if it is handed on at all.
    pub(crate) checked: Option<CheckedPage>,
    /// The exact named ending the rules give it once it has ended.
    pub(crate) ending: Option<PageEnd>,
}

impl ExpectedRequest {
    pub(crate) fn asked(asked_at: u64, search: bool) -> Self {
        Self {
            asked_at,
            search,
            status: Expected::Waiting,
            checked: None,
            ending: None,
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct Oracle {
    pub(crate) dialling: Option<u64>,
    pub(crate) current: Option<u64>,
    pub(crate) closing: Option<u64>,
    pub(crate) last_number: u64,
    pub(crate) requests: BTreeMap<u64, ExpectedRequest>,
    /// Abandoned streams not yet gone, with when each was abandoned.
    pub(crate) abandoned: BTreeMap<(u64, u64), u64>,
    /// The room ledger, kept by transitions alone: a whole body is added
    /// when a read starts and given back the moment the request stops
    /// reading or handing over. An abandoned stream keeps none of it.
    pub(crate) held_room: usize,
    pub(crate) next_request: u64,
    pub(crate) next_stream: u64,
    pub(crate) now: u64,
}

impl Oracle {
    pub(crate) fn room_users(&self) -> usize {
        self.requests
            .values()
            .filter(|request| request.status.holds_room())
            .count()
    }

    pub(crate) fn reading_on(&self, stream: (u64, u64)) -> Option<u64> {
        self.requests
            .iter()
            .find_map(|(id, request)| match request.status {
                Expected::Reading { stream: reading } if reading == stream => Some(*id),
                _ => None,
            })
    }

    fn reading(&self) -> usize {
        self.requests
            .values()
            .filter(|request| matches!(request.status, Expected::Reading { .. }))
            .count()
    }

    /// Whether a waiting request may start reading now, and if not the exact
    /// refusal the rules give, checked in this order: room for a whole body,
    /// a place to be abandoned in that no other read has claimed (at most
    /// six streams are ever being abandoned), and a stream number.
    pub(crate) fn start_verdict(&self, stream_numbers_free: u64) -> Result<(), StartRefusal> {
        if self.room_users() >= PAGE_READING_SLOTS {
            return Err(StartRefusal::NoReadingPlace);
        }
        if self.abandoned.len() + self.reading() >= PAGE_ABANDONING_SLOTS {
            return Err(StartRefusal::NoAbandoningPlace);
        }
        if stream_numbers_free == 0 {
            return Err(StartRefusal::NoStreamNumber);
        }
        Ok(())
    }

    pub(crate) fn can_start(&self, stream_numbers_free: u64) -> bool {
        self.start_verdict(stream_numbers_free).is_ok()
    }

    /// Moves a request and keeps the room ledger.
    pub(crate) fn move_to(&mut self, id: u64, status: Expected) {
        let Some(request) = self.requests.get_mut(&id) else {
            panic!("the oracle moved request {id}, which it never asked");
        };
        match (request.status.holds_room(), status.holds_room()) {
            (true, false) => self.held_room -= PAGE_ROOM_BYTES,
            (false, true) => self.held_room += PAGE_ROOM_BYTES,
            _ => {}
        }
        request.status = status;
    }

    pub(crate) fn end(&mut self, id: u64, end: PageEnd) {
        self.move_to(id, Expected::Ended);
        if let Some(request) = self.requests.get_mut(&id) {
            request.ending = Some(end);
        }
    }
}

/// The real machines, the oracle, and the campaign's reach tracker.
pub(crate) struct GatewayPagesModel {
    pub(crate) connection: ConnectionMachine,
    pub(crate) pages: PageTable,
    pub(crate) oracle: Oracle,
    pub(crate) reach: Rc<RefCell<ReachTracker>>,
}

pub(crate) fn stream_ref((connection, stream_id): (u64, u64)) -> StreamRef {
    StreamRef {
        connection: ConnectionNumber(connection),
        stream_id,
    }
}

/// A generated whole page whose bytes differ per request and per item, so
/// a page handed on for the wrong request or with a changed item fails.
pub(crate) fn generated_page(tc: &TestCase, request: u64) -> CheckedPage {
    let lengths = tc.draw(gs::vecs(gs::integers::<u64>().min_value(1).max_value(48)).max_size(4));
    let items: Vec<RouterFrame> = (0u64..)
        .zip(&lengths)
        .map(|(index, length)| {
            let seed = request.wrapping_mul(31).wrapping_add(index * 7);
            let bytes = (0..*length)
                .map(|offset| u8::try_from(seed.wrapping_add(offset) % 251).unwrap_or_default())
                .collect();
            RouterFrame::new(bytes).unwrap()
        })
        .collect();
    let item_count = u32::try_from(items.len()).unwrap();
    // A router call's answer is handed on exactly as a whole page is.
    let end = if tc.draw(gs::booleans()) {
        PageEnd::Answered {
            item_count,
            reply: Box::new(RouterReply::new(request.to_be_bytes().to_vec()).unwrap()),
        }
    } else {
        PageEnd::Whole {
            as_of: request,
            item_count,
        }
    };
    CheckedPage { end, items }
}

impl GatewayPagesModel {
    /// Marks `label` reached (and records it in Hegel's statistics); call
    /// only after the assertion that decides it.
    pub(crate) fn reached(&self, tc: &TestCase, label: &'static str) {
        tc.event(label);
        self.reach.borrow_mut().mark(label);
    }

    /// Everything a refusal must leave unchanged, read through public getters.
    pub(crate) fn observe(&self) -> String {
        let states: Vec<_> = self
            .oracle
            .requests
            .keys()
            .map(|id| self.pages.state(RequestId(*id)).cloned())
            .collect();
        let publications: Vec<u32> = self
            .oracle
            .requests
            .keys()
            .map(|id| self.pages.publications(RequestId(*id)))
            .collect();
        format!(
            "{:?} {:?} {} {} {:?}",
            self.connection.state(),
            states,
            self.pages.room_held_bytes(),
            self.pages.abandoning_count(),
            publications
        )
    }

    pub(crate) fn refused_without_change(
        &self,
        tc: &TestCase,
        effects: &[PageEffect],
        before: &str,
    ) {
        if effects == [PageEffect::Refused] {
            assert_eq!(self.observe(), before, "a refusal changed the machine");
            self.reached(tc, "reach: page refusal without mutation");
        }
    }

    pub(crate) fn at(&self) -> LinkInstant {
        LinkInstant::from_millis(self.oracle.now)
    }

    /// Asks for a history page and records it in the oracle.
    pub(crate) fn ask_history(&mut self) -> u64 {
        self.oracle.next_request += 1;
        let id = self.oracle.next_request;
        let effects = self.pages.ask(RequestId(id), PageKind::History, self.at());
        assert_eq!(effects, vec![PageEffect::Accepted]);
        self.oracle
            .requests
            .insert(id, ExpectedRequest::asked(self.oracle.now, false));
        id
    }

    /// Starts a read the oracle says is allowed, on a fresh stream.
    pub(crate) fn start_allowed(&mut self, id: u64, connection: u64) -> (u64, u64) {
        assert!(self.oracle.can_start(1), "the caller checked capacity");
        self.oracle.next_stream += 4;
        let stream = (connection, self.oracle.next_stream);
        let result = self
            .pages
            .start_reading(RequestId(id), stream_ref(stream), 1, self.at());
        assert_eq!(result, Ok(()));
        self.oracle.move_to(id, Expected::Reading { stream });
        stream
    }

    /// Cancels a reading request: its stream is shut for reading, its room
    /// is free at once, and the stream is counted until it is gone.
    pub(crate) fn cancel_reading(&mut self, id: u64, stream: (u64, u64)) {
        let room_before = self.pages.room_held_bytes();
        let effects = self.pages.cancel(RequestId(id), self.at());
        assert_eq!(
            effects,
            vec![
                PageEffect::ShutdownRead(stream_ref(stream)),
                PageEffect::Ended {
                    request: RequestId(id),
                    end: PageEnd::Cancelled
                }
            ]
        );
        assert_eq!(
            self.pages.room_held_bytes(),
            room_before - PAGE_ROOM_BYTES,
            "an abandoned request's room is free at once"
        );
        assert!(self.pages.is_abandoning(stream_ref(stream)));
        self.oracle.end(id, PageEnd::Cancelled);
        self.oracle.abandoned.insert(stream, self.oracle.now);
    }
}
