//! V5 for the gateway's connection machine (M5) and page machine (M7),
//! driven together: one connection showing data, pages whole and at most
//! once per request, room within its limit counting abandoned requests,
//! every request ended by its deadline, refusals change nothing.

use std::collections::BTreeMap;

use agentstudio_link_core::{
    ConnectionEvent, ConnectionMachine, DataAdmission, LinkInstant, PAGE_ROOM_BYTES,
    PAGE_ROOM_LIMIT_BYTES, PageEffect, PageKind, PageOutcome, PageState, PageTable, StreamRef,
};
use agentstudio_link_wire::limits::{PAGE_ABANDONING_SLOTS, PAGE_DEADLINE, RELEASE_TIME};
use agentstudio_link_wire::{
    CheckedPage, ConnectionNumber, FramingError, PageEnd, PageRefusalReason, RequestId, RouterFrame,
};
use hegel::TestCase;
use hegel::generators as gs;

const DEADLINE_MS: u64 = PAGE_DEADLINE.as_millis() as u64;
const RELEASE_MS: u64 = RELEASE_TIME.as_millis() as u64;

/// What the rules say a request is, written without reference to PageState.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Expected {
    Waiting,
    Reading { stream: (u64, u64) },
    Checked,
    Shown,
    Ended,
}

#[derive(Clone, Debug)]
struct ExpectedRequest {
    asked_at: u64,
    search: bool,
    status: Expected,
}

#[derive(Debug, Default)]
struct Oracle {
    dialling: Option<u64>,
    current: Option<u64>,
    closing: Option<u64>,
    last_number: u64,
    requests: BTreeMap<u64, ExpectedRequest>,
    abandoned: BTreeMap<(u64, u64), u64>,
    next_request: u64,
    next_stream: u64,
    now: u64,
}

impl Oracle {
    fn room_users(&self) -> usize {
        self.requests
            .values()
            .filter(|request| {
                matches!(request.status, Expected::Reading { .. } | Expected::Checked)
            })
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

fn whole(items: u32) -> CheckedPage {
    CheckedPage {
        items: (0..items)
            .map(|index| RouterFrame::new(vec![index as u8; 8]).unwrap())
            .collect(),
        end: PageEnd::Whole {
            as_of: 77,
            item_count: items,
        },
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
            tc.event("reach: page refusal without mutation");
            assert_eq!(observe(self), before, "a refusal changed the machine");
        }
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
            tc.event("reach: connection lost with pages");
            self.pages.link_lost(ConnectionNumber(number));
            self.oracle.current = None;
            self.oracle.closing = Some(number);
            for request in self.oracle.requests.values_mut() {
                if let Expected::Reading { stream } = request.status
                    && stream.0 == number
                {
                    request.status = Expected::Waiting;
                }
            }
            self.oracle.abandoned.retain(|stream, _| stream.0 != number);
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
        let expected = if self.oracle.current == Some(number) {
            DataAdmission::Current
        } else {
            tc.event("reach: old connection data dropped");
            DataAdmission::Dropped
        };
        assert_eq!(
            self.connection.admit_data(ConnectionNumber(number)),
            expected
        );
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
        let effects = self.pages.ask(
            RequestId(id),
            kind,
            LinkInstant::from_millis(self.oracle.now),
        );
        if kind == PageKind::Search {
            let now = self.oracle.now;
            for (older, request) in self.oracle.requests.iter_mut() {
                if request.search && !matches!(request.status, Expected::Shown | Expected::Ended) {
                    if let Expected::Reading { stream } = request.status {
                        self.oracle.abandoned.insert(stream, now);
                    }
                    request.status = Expected::Ended;
                    tc.event("reach: newer search cancels older");
                    assert!(effects.contains(&PageEffect::Ended {
                        request: RequestId(*older),
                        end: PageEnd::Cancelled
                    }));
                }
            }
        }
        self.oracle.requests.insert(
            id,
            ExpectedRequest {
                asked_at: self.oracle.now,
                search: kind == PageKind::Search,
                status: Expected::Waiting,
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
        let Some(connection) = self.oracle.current else {
            return;
        };
        tc.assume(!waiting.is_empty());
        let id = tc.draw(gs::sampled_from(waiting));
        let stream_numbers_free = tc.draw(gs::integers::<u64>().max_value(3));
        self.oracle.next_stream += 4;
        let stream = (connection, self.oracle.next_stream);
        let allowed = self.oracle.room_users() < 3
            && self.oracle.abandoned.len() < PAGE_ABANDONING_SLOTS
            && stream_numbers_free > 0;
        let result = self.pages.start_reading(
            RequestId(id),
            stream_ref(stream),
            stream_numbers_free,
            LinkInstant::from_millis(self.oracle.now),
        );
        assert_eq!(result.is_ok(), allowed, "start capacity: {result:?}");
        if allowed {
            if self.oracle.abandoned.len() >= 3 {
                tc.event("reach: read started while three streams abandoning");
            }
            if let Some(request) = self.oracle.requests.get_mut(&id) {
                request.status = Expected::Reading { stream };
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
        let effects = self.pages.part_arrived(
            stream_ref(stream),
            1024,
            LinkInstant::from_millis(self.oracle.now),
        );
        let expected_known = self.oracle.reading_on(stream).is_some();
        assert_eq!(effects != [PageEffect::Refused], expected_known);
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
        let outcome = tc.draw(gs::integers::<u8>().max_value(3));
        let checked = match outcome {
            0 => Ok(whole(tc.draw(gs::integers::<u32>().max_value(4)))),
            1 => Ok(CheckedPage {
                items: Vec::new(),
                end: PageEnd::Refused {
                    reason: PageRefusalReason::NotAdmitted,
                },
            }),
            2 => Ok(CheckedPage {
                items: Vec::new(),
                end: PageEnd::Expired,
            }),
            _ => Err(FramingError::TrailingBytesAfterEnding),
        };
        self.pages.stream_finished(stream_ref(stream), checked);
        let id = self.oracle.reading_on(stream).unwrap();
        let request = self.oracle.requests.get_mut(&id).unwrap();
        request.status = if outcome == 0 {
            Expected::Checked
        } else {
            tc.event("reach: refused, expired or bad page ends with nothing shown");
            Expected::Ended
        };
    }

    #[rule]
    fn hand_over(&mut self, tc: TestCase) {
        tc.assume(!self.oracle.requests.is_empty());
        let ids: Vec<u64> = self.oracle.requests.keys().copied().collect();
        let id = tc.draw(gs::sampled_from(ids));
        let before = observe(self);
        let effects = self.pages.hand_over(RequestId(id));
        let request = self.oracle.requests.get_mut(&id).unwrap();
        if request.status == Expected::Checked {
            // A build that never publishes a valid page fails here.
            assert!(
                matches!(effects.as_slice(), [PageEffect::Publish { request, .. }] if request.0 == id),
                "a whole, checked, uncancelled page must be handed on: {effects:?}"
            );
            request.status = Expected::Shown;
            tc.event("reach: page handed on whole");
        } else {
            assert_eq!(effects, vec![PageEffect::Refused]);
            self.refused_without_change(&tc, &effects, &before);
        }
    }

    #[rule]
    fn cancel(&mut self, tc: TestCase) {
        tc.assume(!self.oracle.requests.is_empty());
        let ids: Vec<u64> = self.oracle.requests.keys().copied().collect();
        let id = tc.draw(gs::sampled_from(ids));
        self.pages
            .cancel(RequestId(id), LinkInstant::from_millis(self.oracle.now));
        let now = self.oracle.now;
        let request = self.oracle.requests.get_mut(&id).unwrap();
        match request.status {
            Expected::Waiting => request.status = Expected::Ended,
            Expected::Checked => {
                tc.event("reach: cancel during hand-over");
                request.status = Expected::Ended;
            }
            Expected::Reading { stream } => {
                tc.event("reach: cancel while reading");
                request.status = Expected::Ended;
                self.oracle.abandoned.insert(stream, now);
            }
            Expected::Shown | Expected::Ended => {
                tc.event("reach: cancel after the end has no effect");
            }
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
        for (id, request) in self.oracle.requests.iter_mut() {
            let open = !matches!(request.status, Expected::Shown | Expected::Ended);
            if open && now >= request.asked_at + DEADLINE_MS {
                if let Expected::Reading { stream } = request.status {
                    self.oracle.abandoned.insert(stream, now);
                }
                request.status = Expected::Ended;
                tc.event("reach: request failed at its deadline");
                assert!(effects.iter().any(|effect| matches!(
                    effect,
                    PageEffect::Ended { request, .. } if request.0 == *id
                )));
            }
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
                (Expected::Checked, PageState::HandingOver { .. }) => true,
                (Expected::Shown, PageState::Ended(PageOutcome::Shown)) => true,
                (Expected::Ended, PageState::Ended(PageOutcome::Ended(_))) => true,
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
        assert_eq!(
            self.pages.room_held_bytes(),
            self.oracle.room_users() * PAGE_ROOM_BYTES
        );
        assert!(self.pages.room_held_bytes() <= PAGE_ROOM_LIMIT_BYTES);
        assert_eq!(self.pages.abandoning_count(), self.oracle.abandoned.len());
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
    hegel::stateful::machine(link).run(tc);
}
