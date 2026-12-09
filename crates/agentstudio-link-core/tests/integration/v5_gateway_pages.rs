//! V5 for the gateway's connection machine (M5) and page machine (M7),
//! driven together: one connection showing data, pages whole and at most
//! once per request and byte for byte what the stream finished with, every
//! ending named exactly, room within its limit with an abandoned request's
//! room free at once, every request ended by its deadline, refusals change
//! nothing.
//!
//! Every `reach:` label is recorded after the assertion that decides its
//! step, so a label in the statistics means the deciding check ran.

use std::collections::BTreeMap;

use agentstudio_link_core::{
    ConnectionEvent, ConnectionMachine, DataAdmission, LinkInstant, PAGE_ROOM_BYTES,
    PAGE_ROOM_LIMIT_BYTES, PageEffect, PageKind, PageOutcome, PageState, PageTable, StartRefusal,
    StreamRef,
};
use agentstudio_link_wire::wire_limits::{
    PAGE_ABANDONING_SLOTS, PAGE_DEADLINE, PAGE_READING_SLOTS, RELEASE_TIME,
};
use agentstudio_link_wire::{
    CheckedPage, ConnectionNumber, FramingError, PageEnd, PageFailureReason, PageRefusalReason,
    RequestId, RouterFrame,
};
use hegel::TestCase;
use hegel::generators as gs;

const DEADLINE_MS: u64 = PAGE_DEADLINE.as_millis() as u64;
const RELEASE_MS: u64 = RELEASE_TIME.as_millis() as u64;

/// What the rules say a request is, written without reference to PageState.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Expected {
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
    fn holds_room(self) -> bool {
        matches!(self, Expected::Reading { .. } | Expected::Checked { .. })
    }
}

#[derive(Clone, Debug)]
struct ExpectedRequest {
    asked_at: u64,
    search: bool,
    status: Expected,
    /// The page its stream finished with: what must be handed on, byte for
    /// byte, if it is handed on at all.
    checked: Option<CheckedPage>,
    /// The exact named ending the rules give it once it has ended.
    ending: Option<PageEnd>,
}

#[derive(Debug, Default)]
struct Oracle {
    dialling: Option<u64>,
    current: Option<u64>,
    closing: Option<u64>,
    last_number: u64,
    requests: BTreeMap<u64, ExpectedRequest>,
    /// Abandoned streams not yet gone, with when each was abandoned.
    abandoned: BTreeMap<(u64, u64), u64>,
    /// The room ledger, kept by transitions alone: a whole body is added
    /// when a read starts and given back the moment the request stops
    /// reading or handing over. An abandoned stream keeps none of it.
    held_room: usize,
    next_request: u64,
    next_stream: u64,
    now: u64,
}

impl Oracle {
    fn room_users(&self) -> usize {
        self.requests
            .values()
            .filter(|request| request.status.holds_room())
            .count()
    }

    fn reading_on(&self, stream: (u64, u64)) -> Option<u64> {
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

    /// Room for a whole body, a stream number, and a place to be abandoned
    /// in that no other read has claimed: at most six streams are ever
    /// being abandoned, whatever is cancelled or expires afterwards.
    fn can_start(&self, stream_numbers_free: u64) -> bool {
        self.room_users() < PAGE_READING_SLOTS
            && self.abandoned.len() + self.reading() < PAGE_ABANDONING_SLOTS
            && stream_numbers_free > 0
    }

    /// Moves a request and keeps the room ledger.
    fn move_to(&mut self, id: u64, status: Expected) {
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

    fn end(&mut self, id: u64, end: PageEnd) {
        self.move_to(id, Expected::Ended);
        if let Some(request) = self.requests.get_mut(&id) {
            request.ending = Some(end);
        }
    }
}

struct GatewayLink {
    connection: ConnectionMachine,
    pages: PageTable,
    oracle: Oracle,
}

fn stream_ref((connection, stream_id): (u64, u64)) -> StreamRef {
    StreamRef {
        connection: ConnectionNumber(connection),
        stream_id,
    }
}

/// A generated whole page whose bytes differ per request and per item, so
/// a page handed on for the wrong request or with a changed item fails.
fn generated_page(tc: &TestCase, request: u64) -> CheckedPage {
    let lengths = tc.draw(gs::vecs(gs::integers::<usize>().min_value(1).max_value(48)).max_size(4));
    let items: Vec<RouterFrame> = lengths
        .iter()
        .enumerate()
        .map(|(index, length)| {
            let seed = request as usize * 31 + index * 7;
            RouterFrame::new(
                (0..*length)
                    .map(|offset| ((seed + offset) % 251) as u8)
                    .collect(),
            )
            .unwrap()
        })
        .collect();
    CheckedPage {
        end: PageEnd::Whole {
            as_of: request,
            item_count: items.len() as u32,
        },
        items,
    }
}

/// Everything a refusal must leave unchanged, read through public getters.
fn observe(link: &GatewayLink) -> String {
    let states: Vec<_> = link
        .oracle
        .requests
        .keys()
        .map(|id| link.pages.state(RequestId(*id)).cloned())
        .collect();
    format!(
        "{:?} {:?} {} {} {:?}",
        link.connection.state(),
        states,
        link.pages.room_held_bytes(),
        link.pages.abandoning_count(),
        link.oracle
            .requests
            .keys()
            .map(|id| link.pages.publications(RequestId(*id)))
            .collect::<Vec<_>>()
    )
}

impl GatewayLink {
    fn refused_without_change(&mut self, tc: &TestCase, effects: &[PageEffect], before: &str) {
        if effects == [PageEffect::Refused] {
            assert_eq!(observe(self), before, "a refusal changed the machine");
            tc.event("reach: page refusal without mutation");
        }
    }

    fn at(&self) -> LinkInstant {
        LinkInstant::from_millis(self.oracle.now)
    }

    /// Asks for a history page and records it in the oracle.
    fn ask_history(&mut self) -> u64 {
        self.oracle.next_request += 1;
        let id = self.oracle.next_request;
        let effects = self.pages.ask(RequestId(id), PageKind::History, self.at());
        assert_eq!(effects, vec![PageEffect::Accepted]);
        self.oracle.requests.insert(
            id,
            ExpectedRequest {
                asked_at: self.oracle.now,
                search: false,
                status: Expected::Waiting,
                checked: None,
                ending: None,
            },
        );
        id
    }

    /// Starts a read the oracle says is allowed, on a fresh stream.
    fn start_allowed(&mut self, id: u64, connection: u64) -> (u64, u64) {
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
    fn cancel_reading(&mut self, id: u64, stream: (u64, u64)) {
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

#[hegel::state_machine]
impl GatewayLink {
    #[rule]
    fn dial(&mut self, tc: TestCase) {
        let legal = self.oracle.dialling.is_none()
            && self.oracle.current.is_none()
            && self.oracle.closing.is_none();
        let result = self.connection.apply(ConnectionEvent::DestinationKnown);
        assert_eq!(result.is_ok(), legal, "dial legality");
        if legal {
            self.oracle.last_number += 1;
            self.oracle.dialling = Some(self.oracle.last_number);
            tc.event("reach: dial");
        }
    }

    #[rule]
    fn authenticate_or_fail(&mut self, tc: TestCase) {
        let number = match self.oracle.dialling {
            Some(dialling) if tc.draw(gs::booleans()) => dialling,
            _ => tc.draw(gs::integers::<u64>().max_value(6)),
        };
        let fail = tc.draw(gs::booleans());
        let event = if fail {
            ConnectionEvent::DialFailed {
                number: ConnectionNumber(number),
            }
        } else {
            ConnectionEvent::Authenticated {
                number: ConnectionNumber(number),
            }
        };
        let legal = self.oracle.dialling == Some(number);
        assert_eq!(self.connection.apply(event).is_ok(), legal);
        if legal {
            self.oracle.dialling = None;
            if !fail {
                self.oracle.current = Some(number);
                tc.event("reach: connected");
            }
        }
    }

    /// Dial and authenticate in one step when nothing is open or closing.
    #[rule]
    fn connect(&mut self, tc: TestCase) {
        tc.assume(
            self.oracle.dialling.is_none()
                && self.oracle.current.is_none()
                && self.oracle.closing.is_none(),
        );
        assert!(
            self.connection
                .apply(ConnectionEvent::DestinationKnown)
                .is_ok()
        );
        self.oracle.last_number += 1;
        let number = self.oracle.last_number;
        assert!(
            self.connection
                .apply(ConnectionEvent::Authenticated {
                    number: ConnectionNumber(number),
                })
                .is_ok()
        );
        self.oracle.current = Some(number);
        tc.event("reach: connected");
    }

    #[rule]
    fn lose_connection(&mut self, tc: TestCase) {
        let number = match self.oracle.current {
            Some(current) if tc.draw(gs::booleans()) => current,
            _ => tc.draw(gs::integers::<u64>().max_value(6)),
        };
        let legal = self.oracle.current == Some(number);
        let result = self.connection.apply(ConnectionEvent::Lost {
            number: ConnectionNumber(number),
        });
        assert_eq!(result.is_ok(), legal);
        if legal {
            assert_eq!(
                self.pages.link_lost(ConnectionNumber(number)),
                vec![PageEffect::Accepted]
            );
            self.oracle.current = None;
            self.oracle.closing = Some(number);
            let lost: Vec<(u64, bool)> = self
                .oracle
                .requests
                .iter()
                .filter_map(|(id, request)| match request.status {
                    Expected::Reading { stream } if stream.0 == number => Some((*id, false)),
                    Expected::Checked { connection } if connection == number => Some((*id, true)),
                    _ => None,
                })
                .collect();
            let mut checked_let_go = false;
            for (id, checked) in lost {
                // The attempt ends and its room is freed; the request stays.
                // A checked page this connection delivered is let go: it is
                // never handed on under another connection (R33).
                self.oracle.move_to(id, Expected::Waiting);
                if checked {
                    if let Some(request) = self.oracle.requests.get_mut(&id) {
                        request.checked = None;
                    }
                    assert_eq!(self.pages.checked_page_bytes(RequestId(id)), None);
                    assert_eq!(
                        self.pages.hand_over(RequestId(id), self.at()),
                        vec![PageEffect::Refused],
                        "a lost connection's checked page is never handed on"
                    );
                    checked_let_go = true;
                }
            }
            self.oracle.abandoned.retain(|stream, _| stream.0 != number);
            tc.event("reach: connection lost with pages");
            if checked_let_go {
                tc.event("reach: connection lost with a checked page waiting");
            }
        }
    }

    #[rule]
    fn old_connection_closed(&mut self, tc: TestCase) {
        let number = self
            .oracle
            .closing
            .unwrap_or_else(|| tc.draw(gs::integers::<u64>().max_value(6)));
        let legal = self.oracle.closing == Some(number);
        let result = self.connection.apply(ConnectionEvent::OldClosed {
            number: ConnectionNumber(number),
        });
        assert_eq!(result.is_ok(), legal);
        if legal {
            self.oracle.closing = None;
        }
    }

    #[rule]
    fn data_naming_a_connection(&mut self, tc: TestCase) {
        let number = tc.draw(gs::integers::<u64>().max_value(6));
        let current = self.oracle.current == Some(number);
        let expected = if current {
            DataAdmission::Current
        } else {
            DataAdmission::Dropped
        };
        assert_eq!(
            self.connection.admit_data(ConnectionNumber(number)),
            expected
        );
        if !current {
            tc.event("reach: old connection data dropped");
        }
    }

    #[rule]
    fn ask(&mut self, tc: TestCase) {
        let kind = tc.draw(gs::sampled_from(vec![
            PageKind::History,
            PageKind::Search,
            PageKind::Inspect,
        ]));
        self.oracle.next_request += 1;
        let id = self.oracle.next_request;
        let effects = self.pages.ask(RequestId(id), kind, self.at());
        let mut expected_effects = Vec::new();
        if kind == PageKind::Search {
            let older: Vec<(u64, Expected)> = self
                .oracle
                .requests
                .iter()
                .filter(|(_, request)| {
                    request.search && !matches!(request.status, Expected::Shown | Expected::Ended)
                })
                .map(|(older, request)| (*older, request.status))
                .collect();
            for (older, status) in older {
                if let Expected::Reading { stream } = status {
                    expected_effects.push(PageEffect::ShutdownRead(stream_ref(stream)));
                    self.oracle.abandoned.insert(stream, self.oracle.now);
                }
                expected_effects.push(PageEffect::Ended {
                    request: RequestId(older),
                    end: PageEnd::Cancelled,
                });
                self.oracle.end(older, PageEnd::Cancelled);
            }
        }
        expected_effects.push(PageEffect::Accepted);
        assert_eq!(effects, expected_effects);
        if expected_effects.len() > 1 {
            tc.event("reach: newer search cancels older");
        }
        self.oracle.requests.insert(
            id,
            ExpectedRequest {
                asked_at: self.oracle.now,
                search: kind == PageKind::Search,
                status: Expected::Waiting,
                checked: None,
                ending: None,
            },
        );
    }

    #[rule]
    fn start_reading(&mut self, tc: TestCase) {
        let waiting: Vec<u64> = self
            .oracle
            .requests
            .iter()
            .filter(|(_, request)| request.status == Expected::Waiting)
            .map(|(id, _)| *id)
            .collect();
        tc.assume(self.oracle.current.is_some() && !waiting.is_empty());
        let Some(connection) = self.oracle.current else {
            return;
        };
        let id = tc.draw(gs::sampled_from(waiting));
        let stream_numbers_free = tc.draw(gs::integers::<u64>().max_value(3));
        self.oracle.next_stream += 4;
        let stream = (connection, self.oracle.next_stream);
        let allowed = self.oracle.can_start(stream_numbers_free);
        let abandoning = self.oracle.abandoned.len();
        let result = self.pages.start_reading(
            RequestId(id),
            stream_ref(stream),
            stream_numbers_free,
            self.at(),
        );
        assert_eq!(result.is_ok(), allowed, "start capacity: {result:?}");
        if allowed {
            self.oracle.move_to(id, Expected::Reading { stream });
            if abandoning >= 3 {
                tc.event("reach: read started while three streams abandoning");
            }
        }
    }

    #[rule]
    fn part_arrives(&mut self, tc: TestCase) {
        let reading: Vec<(u64, u64)> = self
            .oracle
            .requests
            .values()
            .filter_map(|request| match request.status {
                Expected::Reading { stream } => Some(stream),
                _ => None,
            })
            .collect();
        let stream = if !reading.is_empty() && tc.draw(gs::booleans()) {
            tc.draw(gs::sampled_from(reading))
        } else {
            (
                tc.draw(gs::integers::<u64>().max_value(6)),
                tc.draw(gs::integers::<u64>().max_value(64)),
            )
        };
        let before = observe(self);
        let effects = self.pages.part_arrived(stream_ref(stream), 1024, self.at());
        // A part is never handed on: a known stream only takes it in.
        let expected = if self.oracle.reading_on(stream).is_some() {
            PageEffect::Accepted
        } else {
            PageEffect::Refused
        };
        assert_eq!(effects, vec![expected]);
        self.refused_without_change(&tc, &effects, &before);
    }

    #[rule]
    fn stream_finishes(&mut self, tc: TestCase) {
        let reading: Vec<(u64, u64)> = self
            .oracle
            .requests
            .values()
            .filter_map(|request| match request.status {
                Expected::Reading { stream } => Some(stream),
                _ => None,
            })
            .collect();
        tc.assume(!reading.is_empty());
        let stream = tc.draw(gs::sampled_from(reading));
        let Some(id) = self.oracle.reading_on(stream) else {
            panic!("the drawn stream is being read");
        };
        let outcome = tc.draw(gs::integers::<u8>().max_value(3));
        let (checked, ending) = match outcome {
            0 => (Ok(generated_page(&tc, id)), None),
            1 => {
                let end = PageEnd::Refused {
                    reason: PageRefusalReason::NotAdmitted,
                };
                (
                    Ok(CheckedPage {
                        items: Vec::new(),
                        end: end.clone(),
                    }),
                    Some(end),
                )
            }
            2 => (
                Ok(CheckedPage {
                    items: Vec::new(),
                    end: PageEnd::Expired,
                }),
                Some(PageEnd::Expired),
            ),
            _ => (
                Err(FramingError::TrailingBytesAfterEnding),
                Some(PageEnd::Failed {
                    reason: PageFailureReason::BadFrame,
                }),
            ),
        };
        let page = checked.as_ref().ok().cloned();
        // Every open request is inside its deadline here: the clock rule
        // ends those past it.
        let effects = self
            .pages
            .stream_finished(stream_ref(stream), checked, self.at());
        match ending {
            None => {
                assert_eq!(effects, vec![PageEffect::Accepted]);
                self.oracle.move_to(
                    id,
                    Expected::Checked {
                        connection: stream.0,
                    },
                );
                if let Some(request) = self.oracle.requests.get_mut(&id) {
                    request.checked = page;
                }
            }
            Some(end) => {
                assert_eq!(
                    effects,
                    vec![PageEffect::Ended {
                        request: RequestId(id),
                        end: end.clone()
                    }]
                );
                self.oracle.end(id, end);
                tc.event("reach: refused, expired or bad page ends named with nothing shown");
            }
        }
    }

    #[rule]
    fn hand_over(&mut self, tc: TestCase) {
        tc.assume(!self.oracle.requests.is_empty());
        let checked: Vec<u64> = self
            .oracle
            .requests
            .iter()
            .filter(|(_, request)| matches!(request.status, Expected::Checked { .. }))
            .map(|(id, _)| *id)
            .collect();
        let ids: Vec<u64> = if !checked.is_empty() && tc.draw(gs::booleans()) {
            checked
        } else {
            self.oracle.requests.keys().copied().collect()
        };
        let id = tc.draw(gs::sampled_from(ids));
        let before = observe(self);
        // Every open request is inside its deadline here: the clock rule
        // ends those past it.
        let effects = self.pages.hand_over(RequestId(id), self.at());
        let request = &self.oracle.requests[&id];
        if matches!(request.status, Expected::Checked { .. }) {
            // A build that never publishes a valid page fails here, and so
            // does one that hands on anything but the checked bytes.
            let Some(page) = request.checked.clone() else {
                panic!("a checked request carries its page");
            };
            assert_eq!(
                effects,
                vec![PageEffect::Publish {
                    request: RequestId(id),
                    page
                }],
                "a whole, checked, uncancelled page is handed on byte for byte"
            );
            self.oracle.move_to(id, Expected::Shown);
            tc.event("reach: page handed on whole");
        } else {
            assert_eq!(effects, vec![PageEffect::Refused]);
            self.refused_without_change(&tc, &effects, &before);
        }
    }

    /// A checked page's turn comes only at or after its deadline (it waited
    /// for room in the queue to the screen, and the gateway read the clock
    /// before its next tick): it ends with its deadline passed, unshown.
    #[rule]
    fn hand_over_at_or_after_the_deadline(&mut self, tc: TestCase) {
        let checked: Vec<u64> = self
            .oracle
            .requests
            .iter()
            .filter(|(_, request)| matches!(request.status, Expected::Checked { .. }))
            .map(|(id, _)| *id)
            .collect();
        tc.assume(!checked.is_empty());
        let id = tc.draw(gs::sampled_from(checked));
        let late = tc.draw(gs::integers::<u64>().max_value(1_000));
        let turn_at = self.oracle.requests[&id].asked_at + DEADLINE_MS + late;
        let effects = self
            .pages
            .hand_over(RequestId(id), LinkInstant::from_millis(turn_at));
        let failed = PageEnd::Failed {
            reason: PageFailureReason::DeadlinePassed,
        };
        assert_eq!(
            effects,
            vec![PageEffect::Ended {
                request: RequestId(id),
                end: failed.clone()
            }],
            "a page whose turn comes at its deadline is never shown"
        );
        self.oracle.end(id, failed);
        tc.event("reach: a checked page's turn at its deadline ends it unshown");
    }

    #[rule]
    fn cancel(&mut self, tc: TestCase) {
        tc.assume(!self.oracle.requests.is_empty());
        let ids: Vec<u64> = self.oracle.requests.keys().copied().collect();
        let id = tc.draw(gs::sampled_from(ids));
        match self.oracle.requests[&id].status {
            Expected::Reading { stream } => {
                self.cancel_reading(id, stream);
                tc.event("reach: cancel while reading");
            }
            status @ (Expected::Waiting | Expected::Checked { .. }) => {
                let room_before = self.pages.room_held_bytes();
                let effects = self.pages.cancel(RequestId(id), self.at());
                assert_eq!(
                    effects,
                    vec![PageEffect::Ended {
                        request: RequestId(id),
                        end: PageEnd::Cancelled
                    }]
                );
                self.oracle.end(id, PageEnd::Cancelled);
                if matches!(status, Expected::Checked { .. }) {
                    assert_eq!(self.pages.room_held_bytes(), room_before - PAGE_ROOM_BYTES);
                    assert_eq!(
                        self.pages.hand_over(RequestId(id), self.at()),
                        vec![PageEffect::Refused]
                    );
                    tc.event("reach: cancel during hand-over");
                }
            }
            Expected::Shown | Expected::Ended => {
                let before = observe(self);
                let effects = self.pages.cancel(RequestId(id), self.at());
                assert_eq!(effects, vec![PageEffect::Accepted]);
                assert_eq!(observe(self), before);
                tc.event("reach: cancel after the end has no effect");
            }
        }
    }

    /// A whole page read to its finish, then a cancel and the hand-over in
    /// a drawn order: the page is handed on whole or not at all (R11).
    #[rule]
    fn whole_page_then_cancel_and_hand_over_in_either_order(&mut self, tc: TestCase) {
        tc.assume(self.oracle.current.is_some() && self.oracle.can_start(1));
        let Some(connection) = self.oracle.current else {
            return;
        };
        let cancel_first = tc.draw(gs::booleans());
        let id = self.ask_history();
        let stream = self.start_allowed(id, connection);
        let page = generated_page(&tc, id);
        assert_eq!(
            self.pages.part_arrived(stream_ref(stream), 512, self.at()),
            vec![PageEffect::Accepted]
        );
        assert_eq!(
            self.pages
                .stream_finished(stream_ref(stream), Ok(page.clone()), self.at()),
            vec![PageEffect::Accepted]
        );
        self.oracle.move_to(id, Expected::Checked { connection });
        if let Some(request) = self.oracle.requests.get_mut(&id) {
            request.checked = Some(page.clone());
        }
        if cancel_first {
            assert_eq!(
                self.pages.cancel(RequestId(id), self.at()),
                vec![PageEffect::Ended {
                    request: RequestId(id),
                    end: PageEnd::Cancelled
                }]
            );
            self.oracle.end(id, PageEnd::Cancelled);
            assert_eq!(
                self.pages.hand_over(RequestId(id), self.at()),
                vec![PageEffect::Refused]
            );
            assert_eq!(self.pages.publications(RequestId(id)), 0);
            tc.event("reach: cancel during hand-over");
        } else {
            assert_eq!(
                self.pages.hand_over(RequestId(id), self.at()),
                vec![PageEffect::Publish {
                    request: RequestId(id),
                    page
                }]
            );
            self.oracle.move_to(id, Expected::Shown);
            assert_eq!(
                self.pages.cancel(RequestId(id), self.at()),
                vec![PageEffect::Accepted]
            );
            assert_eq!(self.pages.publications(RequestId(id)), 1);
            tc.event("reach: hand-over then a late cancel");
        }
    }

    /// Several reads started and abandoned in a row until three to six
    /// streams are abandoning, then a read started behind them while a
    /// place for an abandoned stream is still free.
    #[rule]
    fn reads_abandoned_in_a_row(&mut self, tc: TestCase) {
        let target = tc.draw(
            gs::integers::<usize>()
                .min_value(3)
                .max_value(PAGE_ABANDONING_SLOTS),
        );
        tc.assume(
            self.oracle.current.is_some()
                && self.oracle.can_start(1)
                && self.oracle.abandoned.len() < target,
        );
        let Some(connection) = self.oracle.current else {
            return;
        };
        while self.oracle.abandoned.len() < target && self.oracle.can_start(1) {
            let id = self.ask_history();
            let stream = self.start_allowed(id, connection);
            self.cancel_reading(id, stream);
        }
        let id = self.ask_history();
        if self.oracle.can_start(1) {
            self.start_allowed(id, connection);
            if self.oracle.abandoned.len() >= 3 {
                tc.event("reach: read started while three streams abandoning");
            }
        } else {
            self.oracle.next_stream += 4;
            let refused = self.pages.start_reading(
                RequestId(id),
                stream_ref((connection, self.oracle.next_stream)),
                1,
                self.at(),
            );
            assert_eq!(
                refused,
                Err(StartRefusal::NoAbandoningPlace),
                "no unclaimed place to be abandoned in: the read waits"
            );
            tc.event("reach: abandoning places all claimed refuse a new read");
        }
    }

    #[rule]
    fn abandoned_stream_gone(&mut self, tc: TestCase) {
        tc.assume(!self.oracle.abandoned.is_empty());
        let streams: Vec<(u64, u64)> = self.oracle.abandoned.keys().copied().collect();
        let stream = tc.draw(gs::sampled_from(streams));
        assert_eq!(
            self.pages.stream_gone(stream_ref(stream)),
            vec![PageEffect::Accepted]
        );
        self.oracle.abandoned.remove(&stream);
    }

    #[rule]
    fn advance_clock(&mut self, tc: TestCase) {
        let step = tc.draw(gs::integers::<u64>().max_value(DEADLINE_MS + 1_000));
        self.oracle.now += step;
        let now = self.oracle.now;
        let effects = self.pages.on_tick(LinkInstant::from_millis(now));
        let expired: Vec<(u64, Expected)> = self
            .oracle
            .requests
            .iter()
            .filter(|(_, request)| {
                !matches!(request.status, Expected::Shown | Expected::Ended)
                    && now >= request.asked_at + DEADLINE_MS
            })
            .map(|(id, request)| (*id, request.status))
            .collect();
        let failed = PageEnd::Failed {
            reason: PageFailureReason::DeadlinePassed,
        };
        for (id, status) in &expired {
            if let Expected::Reading { stream } = status {
                assert!(effects.contains(&PageEffect::ShutdownRead(stream_ref(*stream))));
                self.oracle.abandoned.insert(*stream, now);
            }
            assert!(effects.contains(&PageEffect::Ended {
                request: RequestId(*id),
                end: failed.clone()
            }));
            self.oracle.end(*id, failed.clone());
        }
        let ended_effects = effects
            .iter()
            .filter(|effect| matches!(effect, PageEffect::Ended { .. }))
            .count();
        assert_eq!(ended_effects, expired.len(), "only expired requests end");
        if !expired.is_empty() {
            tc.event("reach: request failed at its deadline");
        }
        let stuck = self.oracle.abandoned.len() >= PAGE_ABANDONING_SLOTS
            && self
                .oracle
                .abandoned
                .values()
                .all(|since| now >= since + RELEASE_MS);
        assert_eq!(effects.contains(&PageEffect::ConnectionStuck), stuck);
        if stuck {
            tc.event("reach: six stuck abandoned streams");
        }
    }

    #[invariant(always_run)]
    fn machines_match_the_oracle(&self, _: TestCase) {
        assert_eq!(
            self.connection.current().map(|number| number.0),
            self.oracle.current,
            "only the current connection's data is let through"
        );
        for (id, expected) in &self.oracle.requests {
            let state = self.pages.state(RequestId(*id)).unwrap();
            let matches = match (expected.status, state) {
                (Expected::Waiting, PageState::Asked) => true,
                (Expected::Reading { stream }, PageState::Reading { stream: actual, .. }) => {
                    stream_ref(stream) == *actual
                }
                (
                    Expected::Checked { connection },
                    PageState::HandingOver {
                        page,
                        connection: actual,
                    },
                ) => {
                    expected.checked.as_ref() == Some(page)
                        && ConnectionNumber(connection) == *actual
                }
                (Expected::Shown, PageState::Ended(PageOutcome::Shown)) => true,
                (Expected::Ended, PageState::Ended(PageOutcome::Ended(end))) => {
                    expected.ending.as_ref() == Some(end)
                }
                _ => false,
            };
            assert!(
                matches,
                "request {id}: oracle {expected:?}, machine {state:?}"
            );
            let publications = self.pages.publications(RequestId(*id));
            assert!(publications <= 1, "a page is handed on at most once");
            assert_eq!(publications == 1, expected.status == Expected::Shown);
        }
        // Memory set aside, counting abandoned requests not yet released:
        // the ledger holds a whole body per request reading or handing
        // over, and an abandoned stream holds a place but none of the room.
        assert_eq!(
            self.oracle.held_room,
            self.oracle.room_users() * PAGE_ROOM_BYTES
        );
        assert_eq!(self.pages.room_held_bytes(), self.oracle.held_room);
        assert!(self.pages.room_held_bytes() <= PAGE_ROOM_LIMIT_BYTES);
        assert_eq!(self.pages.abandoning_count(), self.oracle.abandoned.len());
        assert!(self.pages.abandoning_count() <= PAGE_ABANDONING_SLOTS);
        for request in self.pages.open_requests() {
            let asked_at = self.oracle.requests[&request.0].asked_at;
            assert!(
                self.oracle.now < asked_at + DEADLINE_MS,
                "an open request outlived its deadline"
            );
        }
    }
}

#[hegel::test(test_cases = 400)]
fn v5_gateway_connection_and_page_machines_hold_their_rules(tc: TestCase) {
    let link = GatewayLink {
        connection: ConnectionMachine::new(),
        pages: PageTable::new(),
        oracle: Oracle::default(),
    };
    hegel::stateful::machine(link).steps(100).run(tc);
}
