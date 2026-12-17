//! The V5 gateway-pages campaign's page steps (M7), each checked against
//! the oracle in `v5_page_model`: asks and replays, starts and their exact
//! refusals, parts, finishes, hand-overs, cancels, the clock, and the
//! invariant compared after every step. The state machine in
//! `v5_gateway_pages` draws which step runs.

use agentstudio_link_core::{
    AskClass, LinkInstant, PAGE_ROOM_BYTES, PAGE_ROOM_LIMIT_BYTES, PageEffect, PageKind,
    PageOutcome, PageState, StartRefusal,
};
use agentstudio_link_wire::wire_limits::PAGE_ABANDONING_SLOTS;
use agentstudio_link_wire::{
    CheckedPage, ConnectionNumber, FramingError, PageEnd, PageFailureReason, PageRefusalReason,
    RequestId,
};
use hegel::TestCase;
use hegel::generators as gs;

use crate::v5_page_model::{
    DEADLINE_MS, Expected, ExpectedRequest, GatewayPagesModel, RELEASE_MS, finished_ending_label,
    generated_page, stream_ref,
};

impl GatewayPagesModel {
    pub(crate) fn ask_step(&mut self, tc: &TestCase) {
        let kind = tc.draw(gs::sampled_from(vec![
            PageKind::History,
            PageKind::Search,
            PageKind::Inspect,
        ]));
        self.oracle.next_request += 1;
        let id = self.oracle.next_request;
        assert_eq!(self.pages.classify_ask(RequestId(id)), AskClass::Fresh);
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
            self.reached(tc, "reach: newer search cancels older");
        }
        self.oracle.requests.insert(
            id,
            ExpectedRequest::asked(self.oracle.now, kind == PageKind::Search),
        );
    }

    /// A number already asked, open or ended, asked again: a replay, refused
    /// silently with nothing changed and nothing opened (V5).
    pub(crate) fn ask_again_step(&mut self, tc: &TestCase) {
        tc.assume(!self.oracle.requests.is_empty());
        let ids: Vec<u64> = self.oracle.requests.keys().copied().collect();
        let id = tc.draw(gs::sampled_from(ids));
        let kind = tc.draw(gs::sampled_from(vec![
            PageKind::History,
            PageKind::Search,
            PageKind::Inspect,
        ]));
        assert_eq!(self.pages.classify_ask(RequestId(id)), AskClass::Replay);
        let before = self.observe();
        let effects = self.pages.ask(RequestId(id), kind, self.at());
        assert_eq!(effects, vec![PageEffect::Refused]);
        assert_eq!(self.observe(), before, "a replay changed the machine");
        self.reached(tc, "reach: a replayed number is refused silently");
    }

    pub(crate) fn start_reading_step(&mut self, tc: &TestCase) {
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
        let verdict = self.oracle.start_verdict(stream_numbers_free);
        let abandoning = self.oracle.abandoned.len();
        let before = self.observe();
        let result = self.pages.start_reading(
            RequestId(id),
            stream_ref(stream),
            stream_numbers_free,
            self.at(),
        );
        assert_eq!(result, verdict, "the exact start verdict");
        match verdict {
            Ok(()) => {
                self.oracle.move_to(id, Expected::Reading { stream });
                if abandoning >= 3 {
                    self.reached(tc, "reach: read started while three streams abandoning");
                }
            }
            Err(refusal) => {
                assert_eq!(
                    self.observe(),
                    before,
                    "a refused start changed the machine"
                );
                let label = match refusal {
                    StartRefusal::NoReadingPlace => "reach: read refused: no reading place",
                    StartRefusal::NoStreamNumber => "reach: read refused: no stream number",
                    StartRefusal::NoAbandoningPlace => {
                        "reach: abandoning places all claimed refuse a new read"
                    }
                    StartRefusal::NotAsked => panic!("the drawn request was waiting"),
                };
                self.reached(tc, label);
            }
        }
    }

    pub(crate) fn part_arrives_step(&mut self, tc: &TestCase) {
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
        let before = self.observe();
        let effects = self.pages.part_arrived(stream_ref(stream), 1024, self.at());
        // A part is never handed on: a known stream only takes it in.
        let expected = if self.oracle.reading_on(stream).is_some() {
            PageEffect::Accepted
        } else {
            PageEffect::Refused
        };
        assert_eq!(effects, vec![expected]);
        self.refused_without_change(tc, &effects, &before);
    }

    pub(crate) fn stream_finishes_step(&mut self, tc: &TestCase) {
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
        let (checked, ending) = drawn_finish(tc, id);
        let page = checked.as_ref().ok().cloned();
        // Every open request is inside its deadline here: the clock step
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
                let label = finished_ending_label(&end);
                assert_eq!(
                    effects,
                    vec![PageEffect::Ended {
                        request: RequestId(id),
                        end: end.clone()
                    }]
                );
                self.oracle.end(id, end);
                self.reached(tc, label);
            }
        }
    }

    pub(crate) fn hand_over_step(&mut self, tc: &TestCase) {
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
        let before = self.observe();
        // Every open request is inside its deadline here: the clock step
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
            self.reached(tc, "reach: page handed on whole");
        } else {
            assert_eq!(effects, vec![PageEffect::Refused]);
            self.refused_without_change(tc, &effects, &before);
        }
    }

    /// A checked page's turn comes only at or after its deadline (it waited
    /// for room in the queue to the screen, and the gateway read the clock
    /// before its next tick): it ends with its deadline passed, unshown.
    pub(crate) fn hand_over_at_or_after_the_deadline_step(&mut self, tc: &TestCase) {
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
        self.reached(
            tc,
            "reach: a checked page's turn at its deadline ends it unshown",
        );
    }

    pub(crate) fn cancel_step(&mut self, tc: &TestCase) {
        tc.assume(!self.oracle.requests.is_empty());
        let ids: Vec<u64> = self.oracle.requests.keys().copied().collect();
        let id = tc.draw(gs::sampled_from(ids));
        match self.oracle.requests[&id].status {
            Expected::Reading { stream } => {
                self.cancel_reading(id, stream);
                self.reached(tc, "reach: cancel while reading");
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
                    self.reached(tc, "reach: cancel during hand-over");
                }
            }
            Expected::Shown | Expected::Ended => {
                let before = self.observe();
                let effects = self.pages.cancel(RequestId(id), self.at());
                assert_eq!(effects, vec![PageEffect::Accepted]);
                assert_eq!(self.observe(), before);
                self.reached(tc, "reach: cancel after the end has no effect");
            }
        }
    }

    /// A whole page read to its finish, then a cancel and the hand-over in
    /// a drawn order: the page is handed on whole or not at all (R11).
    pub(crate) fn whole_page_then_cancel_and_hand_over_step(&mut self, tc: &TestCase) {
        tc.assume(self.oracle.current.is_some() && self.oracle.can_start(1));
        let Some(connection) = self.oracle.current else {
            return;
        };
        let cancel_first = tc.draw(gs::booleans());
        let id = self.ask_history();
        let stream = self.start_allowed(id, connection);
        let page = generated_page(tc, id);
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
            self.reached(tc, "reach: cancel during hand-over");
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
            self.reached(tc, "reach: hand-over then a late cancel");
        }
    }

    /// Several reads started and abandoned in a row until three to six
    /// streams are abandoning, then a read started behind them while a
    /// place for an abandoned stream is still free.
    pub(crate) fn reads_abandoned_in_a_row_step(&mut self, tc: &TestCase) {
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
        match self.oracle.start_verdict(1) {
            Ok(()) => {
                self.start_allowed(id, connection);
                if self.oracle.abandoned.len() >= 3 {
                    self.reached(tc, "reach: read started while three streams abandoning");
                }
            }
            Err(verdict) => {
                self.oracle.next_stream += 4;
                let refused = self.pages.start_reading(
                    RequestId(id),
                    stream_ref((connection, self.oracle.next_stream)),
                    1,
                    self.at(),
                );
                assert_eq!(refused, Err(verdict), "the read waits, refused exactly");
                if verdict == StartRefusal::NoAbandoningPlace {
                    self.reached(tc, "reach: abandoning places all claimed refuse a new read");
                }
            }
        }
    }

    pub(crate) fn abandoned_stream_gone_step(&mut self, tc: &TestCase) {
        tc.assume(!self.oracle.abandoned.is_empty());
        let streams: Vec<(u64, u64)> = self.oracle.abandoned.keys().copied().collect();
        let stream = tc.draw(gs::sampled_from(streams));
        assert_eq!(
            self.pages.stream_gone(stream_ref(stream)),
            vec![PageEffect::Accepted]
        );
        self.oracle.abandoned.remove(&stream);
    }

    pub(crate) fn advance_clock_step(&mut self, tc: &TestCase) {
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
            self.reached(tc, "reach: request failed at its deadline");
        }
        let stuck = self.oracle.abandoned.len() >= PAGE_ABANDONING_SLOTS
            && self
                .oracle
                .abandoned
                .values()
                .all(|since| now >= since + RELEASE_MS);
        assert_eq!(effects.contains(&PageEffect::ConnectionStuck), stuck);
        if stuck {
            self.reached(tc, "reach: six stuck abandoned streams");
        }
    }

    /// The machines match the oracle after every step.
    pub(crate) fn check_against_the_oracle(&self) {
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

/// How a drawn stream finishes: a whole page, or one of the named endings
/// the rules give (refused for each reason, expired, a bad frame), with the
/// ending the request must end with.
fn drawn_finish(tc: &TestCase, id: u64) -> (Result<CheckedPage, FramingError>, Option<PageEnd>) {
    let ended = |end: PageEnd| {
        (
            Ok(CheckedPage {
                items: Vec::new(),
                end: end.clone(),
            }),
            Some(end),
        )
    };
    match tc.draw(gs::integers::<u8>().max_value(7)) {
        0 => (Ok(generated_page(tc, id)), None),
        1 => ended(PageEnd::Refused {
            reason: PageRefusalReason::NotAdmitted,
        }),
        6 => ended(PageEnd::Refused {
            reason: PageRefusalReason::TicketRequired,
        }),
        7 => ended(PageEnd::Refused {
            reason: PageRefusalReason::IdentityNotCurrent,
        }),
        2 => ended(PageEnd::Refused {
            reason: PageRefusalReason::UnknownSession,
        }),
        3 => ended(PageEnd::Refused {
            reason: PageRefusalReason::BadRequest,
        }),
        4 => ended(PageEnd::Expired),
        _ => (
            Err(FramingError::TrailingBytesAfterEnding),
            Some(PageEnd::Failed {
                reason: PageFailureReason::BadFrame,
            }),
        ),
    }
}
