//! V5 for the gateway's connection machine (M5) and page machine (M7),
//! driven together: one connection showing data, pages whole and at most
//! once per request and byte for byte what the stream finished with, every
//! ending named exactly, room within its limit with an abandoned request's
//! room free at once, every request ended by its deadline, refusals exact
//! and changing nothing.
//!
//! The campaign owns a `ReachTracker` across every generated case and ends
//! with `assert_all_reached`, so a branch the generators stop reaching fails
//! the test instead of passing vacuously. Its seed is printed and replays
//! with `HEGEL_SEED`.

use std::cell::RefCell;
use std::rc::Rc;

use agentstudio_link_core::{
    ConnectionEvent, ConnectionMachine, ConnectionState, DataAdmission, PageEffect, PageTable,
    RefusedConnectionEvent,
};
use agentstudio_link_wire::{ConnectionNumber, RequestId};
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::TestCase;
use hegel::generators as gs;

use crate::v5_page_model::{Expected, GATEWAY_PAGE_REACH, GatewayPagesModel, Oracle};

impl GatewayPagesModel {
    /// Applies a connection event and checks the exact verdict: `Ok` when
    /// the rules allow it, otherwise `RefusedConnectionEvent` with the state
    /// unchanged and the refusal counted.
    fn apply_connection_event(&mut self, tc: &TestCase, event: ConnectionEvent, legal: bool) {
        let state_before = self.connection.state();
        let refused_before = self.connection.refused_events();
        let result = self.connection.apply(event);
        if legal {
            assert_eq!(result, Ok(()), "{event:?} is allowed in {state_before:?}");
        } else {
            assert_eq!(
                result,
                Err(RefusedConnectionEvent),
                "{event:?} is refused in {state_before:?}"
            );
            assert_eq!(
                self.connection.state(),
                state_before,
                "a refusal changed the state"
            );
            assert_eq!(self.connection.refused_events(), refused_before + 1);
            self.reached(tc, "reach: connection event refused without change");
        }
    }

    /// A drawn connection number: usually the one the oracle expects, else
    /// any of the first few, so stale and unknown numbers are tried too.
    fn drawn_number(tc: &TestCase, expected: Option<u64>) -> u64 {
        match expected {
            Some(number) if tc.draw(gs::booleans()) => number,
            _ => tc.draw(gs::integers::<u64>().max_value(6)),
        }
    }
}

#[hegel::state_machine]
impl GatewayPagesModel {
    #[rule]
    fn dial(&mut self, tc: TestCase) {
        let legal = self.oracle.dialling.is_none()
            && self.oracle.current.is_none()
            && self.oracle.closing.is_none();
        self.apply_connection_event(&tc, ConnectionEvent::DestinationKnown, legal);
        if legal {
            self.oracle.last_number += 1;
            self.oracle.dialling = Some(self.oracle.last_number);
            assert_eq!(
                self.connection.state(),
                ConnectionState::Connecting {
                    number: ConnectionNumber(self.oracle.last_number)
                }
            );
            self.reached(&tc, "reach: dial");
        }
    }

    #[rule]
    fn authenticate_or_fail(&mut self, tc: TestCase) {
        let number = Self::drawn_number(&tc, self.oracle.dialling);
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
        self.apply_connection_event(&tc, event, legal);
        if legal {
            self.oracle.dialling = None;
            if !fail {
                self.oracle.current = Some(number);
                self.reached(&tc, "reach: connected");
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
        self.apply_connection_event(&tc, ConnectionEvent::DestinationKnown, true);
        self.oracle.last_number += 1;
        let number = self.oracle.last_number;
        self.apply_connection_event(
            &tc,
            ConnectionEvent::Authenticated {
                number: ConnectionNumber(number),
            },
            true,
        );
        self.oracle.current = Some(number);
        self.reached(&tc, "reach: connected");
    }

    #[rule]
    fn lose_connection(&mut self, tc: TestCase) {
        let number = Self::drawn_number(&tc, self.oracle.current);
        let legal = self.oracle.current == Some(number);
        self.apply_connection_event(
            &tc,
            ConnectionEvent::Lost {
                number: ConnectionNumber(number),
            },
            legal,
        );
        if !legal {
            return;
        }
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
            // The attempt ends and its room is freed; the request stays. A
            // checked page this connection delivered is let go: it is never
            // handed on under another connection (R33).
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
        self.reached(&tc, "reach: connection lost with pages");
        if checked_let_go {
            self.reached(&tc, "reach: connection lost with a checked page waiting");
        }
    }

    #[rule]
    fn old_connection_closed(&mut self, tc: TestCase) {
        let number = Self::drawn_number(&tc, self.oracle.closing);
        let legal = self.oracle.closing == Some(number);
        self.apply_connection_event(
            &tc,
            ConnectionEvent::OldClosed {
                number: ConnectionNumber(number),
            },
            legal,
        );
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
            self.reached(&tc, "reach: old connection data dropped");
        }
    }

    #[rule]
    fn ask(&mut self, tc: TestCase) {
        self.ask_step(&tc);
    }

    #[rule]
    fn ask_again(&mut self, tc: TestCase) {
        self.ask_again_step(&tc);
    }

    #[rule]
    fn start_reading(&mut self, tc: TestCase) {
        self.start_reading_step(&tc);
    }

    #[rule]
    fn part_arrives(&mut self, tc: TestCase) {
        self.part_arrives_step(&tc);
    }

    #[rule]
    fn stream_finishes(&mut self, tc: TestCase) {
        self.stream_finishes_step(&tc);
    }

    #[rule]
    fn hand_over(&mut self, tc: TestCase) {
        self.hand_over_step(&tc);
    }

    #[rule]
    fn hand_over_at_or_after_the_deadline(&mut self, tc: TestCase) {
        self.hand_over_at_or_after_the_deadline_step(&tc);
    }

    #[rule]
    fn cancel(&mut self, tc: TestCase) {
        self.cancel_step(&tc);
    }

    #[rule]
    fn whole_page_then_cancel_and_hand_over_in_either_order(&mut self, tc: TestCase) {
        self.whole_page_then_cancel_and_hand_over_step(&tc);
    }

    #[rule]
    fn reads_abandoned_in_a_row(&mut self, tc: TestCase) {
        self.reads_abandoned_in_a_row_step(&tc);
    }

    #[rule]
    fn abandoned_stream_gone(&mut self, tc: TestCase) {
        self.abandoned_stream_gone_step(&tc);
    }

    #[rule]
    fn advance_clock(&mut self, tc: TestCase) {
        self.advance_clock_step(&tc);
    }

    #[invariant(always_run)]
    fn machines_match_the_oracle(&self, _: TestCase) {
        self.check_against_the_oracle();
    }
}

#[test]
fn v5_gateway_connection_and_page_machines_hold_their_rules() {
    let reach = Rc::new(RefCell::new(ReachTracker::new(GATEWAY_PAGE_REACH)));
    hegel::Hegel::new(|tc| {
        let model = GatewayPagesModel {
            connection: ConnectionMachine::new(),
            pages: PageTable::new(),
            oracle: Oracle::default(),
            reach: Rc::clone(&reach),
        };
        hegel::stateful::machine(model).steps(100).run(tc);
    })
    .settings(campaign_settings("v5 gateway pages", 400))
    .run();
    let reach = reach.borrow();
    println!("v5 gateway pages reach: {reach:?}");
    reach.assert_all_reached();
}
