//! V5 for the daemon's offer machine (M8): stopped streams first, control
//! first, then the session on the screen (its page gets a turn after at most
//! A29's live offers), then everything else; one piece of history a turn at
//! most 16 KiB; every byte offered once and in order; the applied switch
//! number never goes down; a command stream's reply goes at rank 1 with
//! control, and a command stream past the upward slots is refused with no
//! state change (R7, R9, R10, R13, R49).
//!
//! Each case generates its own lane layout: one to three sessions, each with
//! a live lane, a page lane or both, beside the control lane. The piece size
//! and A29's count are contract constants and stay fixed. The campaign owns
//! a `ReachTracker` across every case and ends with `assert_all_reached`;
//! its seed is printed and replays with `HEGEL_SEED`.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;

use agentstudio_link_core::OfferMachine;
use agentstudio_link_wire::wire_limits::{
    LIVE_OFFERS_BEFORE_PAGE_TURN, OFFER_PIECE_BYTES, UPWARD_STREAM_SLOTS,
};
use agentstudio_link_wire::{
    OfferClass, ScreenFocus, SessionRef, StreamKind, StreamRefusal, SwitchNumber,
};
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::TestCase;
use hegel::generators as gs;

const CONTROL: u64 = 0;
const SESSION_NAMES: [char; 3] = ['a', 'b', 'c'];

/// Every branch the offer campaign must reach.
const OFFER_REACH: &[&str] = &[
    "reach: late lower switch ignored",
    "reach: a stopped stream takes no more bytes",
    "reach: command stream past the slots refused without mutation",
    "reach: a command reply offered at rank 1",
    "reach: a command reply went before a ready screen lane",
    "reach: stopped stream handled first",
    "reach: the screen goes before a ready background lane",
    "reach: page waited four live offers",
    "reach: waiting page got its turn",
    "reach: a lane layout without a page lane",
    "reach: a lane layout of three sessions",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LaneRole {
    Control,
    /// A command stream's reply: rank 1 with control (R49).
    Command,
    Live(char),
    Page(char),
}

fn session(name: char) -> SessionRef {
    SessionRef {
        session_id: name.to_string(),
        history: 1,
    }
}

/// A generated lane layout: control, then for each of one to three
/// sessions a live lane, a page lane or both.
fn drawn_lanes(tc: &TestCase) -> Vec<(u64, LaneRole)> {
    let sessions = tc.draw(gs::integers::<usize>().min_value(1).max_value(3));
    let mut lanes = vec![(CONTROL, LaneRole::Control)];
    let mut next_stream = 4;
    for name in SESSION_NAMES.iter().take(sessions) {
        let (live, page) = match tc.draw(gs::integers::<u8>().max_value(2)) {
            0 => (true, false),
            1 => (false, true),
            _ => (true, true),
        };
        for (wanted, role) in [(live, LaneRole::Live(*name)), (page, LaneRole::Page(*name))] {
            if wanted {
                lanes.push((next_stream, role));
                next_stream += 4;
            }
        }
    }
    lanes
}

#[derive(Debug, Default)]
struct Oracle {
    applied: Option<(u64, char)>,
    /// Bytes not yet offered, per open lane, in order.
    unsent: BTreeMap<u64, VecDeque<u8>>,
    stop_pending: BTreeSet<u64>,
    closed: BTreeSet<u64>,
    page_waited_turns: u32,
    next_fill: u8,
}

struct DaemonOffers {
    machine: OfferMachine,
    lanes: Vec<(u64, LaneRole)>,
    session_names: Vec<char>,
    oracle: Oracle,
    reach: Rc<RefCell<ReachTracker>>,
}

impl DaemonOffers {
    /// Marks `label` reached; call only after its deciding assertion.
    fn reached(&self, tc: &TestCase, label: &'static str) {
        tc.event(label);
        self.reach.borrow_mut().mark(label);
    }

    fn role(&self, stream_id: u64) -> LaneRole {
        self.lanes
            .iter()
            .find(|(id, _)| *id == stream_id)
            .map(|(_, role)| *role)
            .unwrap()
    }

    fn on_screen(&self, role: LaneRole) -> bool {
        match role {
            LaneRole::Live(name) | LaneRole::Page(name) => self
                .oracle
                .applied
                .is_some_and(|(_, applied)| applied == name),
            LaneRole::Control | LaneRole::Command => false,
        }
    }

    /// Control and command replies: drained first every turn.
    fn rank_one(role: LaneRole) -> bool {
        matches!(role, LaneRole::Control | LaneRole::Command)
    }

    fn ready(&self, stream_id: u64, writable: &BTreeMap<u64, bool>) -> bool {
        !self.oracle.closed.contains(&stream_id)
            && !self.oracle.stop_pending.contains(&stream_id)
            && writable[&stream_id]
            && self
                .oracle
                .unsent
                .get(&stream_id)
                .is_some_and(|bytes| !bytes.is_empty())
    }
}

#[hegel::state_machine]
impl DaemonOffers {
    #[rule]
    fn data_ready(&mut self, tc: TestCase) {
        let (stream_id, role) = tc.draw(gs::sampled_from(self.lanes.clone()));
        let len = match role {
            LaneRole::Page(_) => tc.draw(gs::integers::<usize>().min_value(1).max_value(40_000)),
            _ => tc.draw(gs::integers::<usize>().min_value(1).max_value(64)),
        };
        self.oracle.next_fill = self.oracle.next_fill.wrapping_add(1);
        let bytes: Vec<u8> = (0..len)
            .scan(self.oracle.next_fill, |fill, _| {
                let byte = *fill;
                *fill = fill.wrapping_add(1);
                Some(byte)
            })
            .collect();
        let accepted = self.machine.enqueue(stream_id, bytes.clone());
        let open = !self.oracle.closed.contains(&stream_id)
            && !self.oracle.stop_pending.contains(&stream_id);
        assert_eq!(accepted, open, "a stopped stream takes no more bytes");
        if open {
            self.oracle
                .unsent
                .entry(stream_id)
                .or_default()
                .extend(bytes);
        } else {
            self.reached(&tc, "reach: a stopped stream takes no more bytes");
        }
    }

    #[rule]
    fn switch(&mut self, tc: TestCase) {
        let number = tc.draw(gs::integers::<u64>().max_value(10));
        let name = tc.draw(gs::sampled_from(self.session_names.clone()));
        self.machine.apply_focus(&ScreenFocus {
            switch_number: SwitchNumber(number),
            session: session(name),
        });
        let newer = self
            .oracle
            .applied
            .is_none_or(|(applied, _)| number > applied);
        if newer {
            self.oracle.applied = Some((number, name));
        }
        let applied = self
            .machine
            .applied()
            .map(|focus| (focus.switch_number.0, focus.session.session_id.clone()));
        assert_eq!(
            applied,
            self.oracle
                .applied
                .map(|(number, name)| (number, name.to_string())),
            "the highest switch seen stays applied"
        );
        if !newer {
            self.reached(&tc, "reach: late lower switch ignored");
        }
    }

    #[rule]
    fn stop(&mut self, tc: TestCase) {
        let (stream_id, role) = tc.draw(gs::sampled_from(self.lanes.clone()));
        tc.assume(role != LaneRole::Control);
        self.machine.stop(stream_id);
        if !self.oracle.closed.contains(&stream_id) {
            self.oracle.stop_pending.insert(stream_id);
        }
    }

    #[rule]
    fn command_stream_opened(&mut self, tc: TestCase) {
        let open_commands = self
            .lanes
            .iter()
            .filter(|(stream_id, role)| {
                *role == LaneRole::Command && !self.oracle.closed.contains(stream_id)
            })
            .count();
        let stream_id = 1000 + 4 * self.lanes.len() as u64;
        if open_commands < UPWARD_STREAM_SLOTS {
            assert_eq!(
                self.machine.open_lane(stream_id, StreamKind::Command, None),
                Ok(())
            );
            self.lanes.push((stream_id, LaneRole::Command));
            return;
        }
        let before = format!("{:?}", self.machine).replace(
            &format!("refused_commands: {}", self.machine.refused_commands()),
            "",
        );
        let refused_before = self.machine.refused_commands();
        let result = self.machine.open_lane(stream_id, StreamKind::Command, None);
        assert_eq!(result, Err(StreamRefusal::CommandStreamsFull));
        assert_eq!(self.machine.refused_commands(), refused_before + 1);
        let after = format!("{:?}", self.machine).replace(
            &format!("refused_commands: {}", self.machine.refused_commands()),
            "",
        );
        assert_eq!(before, after, "a refused command changed machine state");
        self.reached(
            &tc,
            "reach: command stream past the slots refused without mutation",
        );
    }

    #[rule]
    fn turn(&mut self, tc: TestCase) {
        let writable: BTreeMap<u64, bool> = self
            .lanes
            .iter()
            .map(|(stream_id, _)| (*stream_id, tc.draw(gs::booleans())))
            .collect();
        self.check_turn(&tc, &writable);
    }

    /// On-screen live text that never pauses while its page waits: several
    /// fully writable turns, live text queued again before each.
    #[rule]
    fn on_screen_live_never_pauses(&mut self, tc: TestCase) {
        let Some((_, name)) = self.oracle.applied else {
            return;
        };
        let live = self
            .lanes
            .iter()
            .find(|(_, role)| *role == LaneRole::Live(name))
            .map(|(stream_id, _)| *stream_id);
        tc.assume(live.is_some());
        let Some(live) = live else {
            return;
        };
        let turns = tc.draw(gs::integers::<u32>().min_value(1).max_value(8));
        let writable: BTreeMap<u64, bool> = self
            .lanes
            .iter()
            .map(|(stream_id, _)| (*stream_id, true))
            .collect();
        for _ in 0..turns {
            if self.machine.enqueue(live, vec![9; 5]) {
                self.oracle.unsent.entry(live).or_default().extend([9; 5]);
            }
            self.check_turn(&tc, &writable);
        }
    }

    #[invariant(always_run)]
    fn applied_switch_is_the_highest_seen(&self, _: TestCase) {
        let applied = self
            .machine
            .applied()
            .map(|focus| (focus.switch_number.0, focus.session.session_id.clone()));
        let expected = self
            .oracle
            .applied
            .map(|(number, name)| (number, name.to_string()));
        assert_eq!(applied, expected);
        // The daemon's link memory is exactly the bytes not yet offered.
        let unsent: usize = self.oracle.unsent.values().map(VecDeque::len).sum();
        assert_eq!(self.machine.tracked_bytes(), unsent);
    }
}

impl DaemonOffers {
    fn check_turn(&mut self, tc: &TestCase, writable: &BTreeMap<u64, bool>) {
        let ready_before: BTreeMap<u64, bool> = self
            .lanes
            .iter()
            .map(|(stream_id, _)| (*stream_id, self.ready(*stream_id, writable)))
            .collect();
        let plan = self.machine.turn(|stream_id| writable[&stream_id]);

        // 1. Stopped streams first; nothing more of them is offered.
        let stopped: Vec<u64> = std::mem::take(&mut self.oracle.stop_pending)
            .into_iter()
            .collect();
        assert_eq!(plan.cancelled_reads, stopped);
        for stream_id in &stopped {
            self.oracle.closed.insert(*stream_id);
            self.oracle.unsent.remove(stream_id);
            self.reached(tc, "reach: stopped stream handled first");
        }

        // Every byte offered is the next unsent byte of its open lane.
        let mut seen_non_control = false;
        let mut history_writes = 0;
        for write in &plan.writes {
            assert!(!self.oracle.closed.contains(&write.stream_id));
            let role = self.role(write.stream_id);
            let unsent = self.oracle.unsent.get_mut(&write.stream_id).unwrap();
            let expected: Vec<u8> = unsent.drain(..write.bytes.len()).collect();
            assert_eq!(write.bytes, expected, "bytes offered out of order");
            if Self::rank_one(role) {
                assert!(!seen_non_control, "control must go first");
                assert_eq!(write.class, OfferClass::Control);
                assert!(!write.history, "a command reply is never history");
                if role == LaneRole::Command {
                    self.reached(tc, "reach: a command reply offered at rank 1");
                }
            } else {
                assert!(!seen_non_control, "one non-control offer a turn");
                seen_non_control = true;
            }
            if write.history {
                history_writes += 1;
                assert!(write.bytes.len() <= OFFER_PIECE_BYTES);
            }
        }
        assert!(
            history_writes <= 1,
            "never more than one piece of history a turn"
        );
        for (stream_id, role) in &self.lanes {
            if Self::rank_one(*role) && ready_before[stream_id] {
                assert!(
                    self.oracle.unsent[stream_id].is_empty(),
                    "ready control and command replies are drained every turn"
                );
            }
        }
        let command_written = plan
            .writes
            .iter()
            .any(|write| self.role(write.stream_id) == LaneRole::Command);

        // The session on the screen comes before everything else.
        let on_screen_ready: Vec<u64> = self
            .lanes
            .iter()
            .filter(|(stream_id, role)| ready_before[stream_id] && self.on_screen(*role))
            .map(|(stream_id, _)| *stream_id)
            .collect();
        let background_ready = self.lanes.iter().any(|(stream_id, role)| {
            !Self::rank_one(*role) && !self.on_screen(*role) && ready_before[stream_id]
        });
        let non_control = plan
            .writes
            .iter()
            .find(|write| !Self::rank_one(self.role(write.stream_id)));
        if on_screen_ready.is_empty() {
            assert_eq!(non_control.is_some(), background_ready);
        } else {
            let write = non_control.unwrap();
            assert!(self.on_screen(self.role(write.stream_id)), "screen first");
            if background_ready {
                self.reached(tc, "reach: the screen goes before a ready background lane");
            }
            if command_written {
                self.reached(tc, "reach: a command reply went before a ready screen lane");
            }
        }

        // A29: the on-screen page waits at most four live offers.
        let page_waiting = on_screen_ready
            .iter()
            .any(|stream_id| matches!(self.role(*stream_id), LaneRole::Page(_)));
        let page_offered = non_control.is_some_and(|write| write.history)
            && on_screen_ready.contains(&non_control.map_or(u64::MAX, |write| write.stream_id));
        let waited_before = self.oracle.page_waited_turns;
        if page_waiting && !page_offered {
            self.oracle.page_waited_turns += 1;
        } else {
            self.oracle.page_waited_turns = 0;
        }
        assert!(
            self.oracle.page_waited_turns <= LIVE_OFFERS_BEFORE_PAGE_TURN,
            "live text starved the on-screen page"
        );
        if self.oracle.page_waited_turns == LIVE_OFFERS_BEFORE_PAGE_TURN {
            self.reached(tc, "reach: page waited four live offers");
        }
        if page_offered && waited_before > 0 {
            self.reached(tc, "reach: waiting page got its turn");
        }
    }
}

#[test]
fn v5_offer_machine_orders_offers_and_carries_commands_at_rank_one() {
    let reach = Rc::new(RefCell::new(ReachTracker::new(OFFER_REACH)));
    hegel::Hegel::new(|tc| {
        let lanes = drawn_lanes(&tc);
        let mut machine = OfferMachine::new();
        for (stream_id, role) in &lanes {
            let (kind, lane_session) = match role {
                LaneRole::Control => (StreamKind::Control, None),
                LaneRole::Command => (StreamKind::Command, None),
                LaneRole::Live(name) => (StreamKind::LiveFollow, Some(session(*name))),
                LaneRole::Page(name) => (StreamKind::Page, Some(session(*name))),
            };
            machine.open_lane(*stream_id, kind, lane_session).unwrap();
        }
        let mut session_names: Vec<char> = lanes
            .iter()
            .filter_map(|(_, role)| match role {
                LaneRole::Live(name) | LaneRole::Page(name) => Some(*name),
                LaneRole::Control | LaneRole::Command => None,
            })
            .collect();
        session_names.dedup();
        let offers = DaemonOffers {
            machine,
            lanes,
            session_names,
            oracle: Oracle::default(),
            reach: Rc::clone(&reach),
        };
        let without_page_lane = !offers
            .lanes
            .iter()
            .any(|(_, role)| matches!(role, LaneRole::Page(_)));
        let three_sessions = offers.session_names.len() == SESSION_NAMES.len();
        hegel::stateful::machine(offers).run(tc);
        // Marked only once the whole case's assertions have passed.
        if without_page_lane {
            reach
                .borrow_mut()
                .mark("reach: a lane layout without a page lane");
        }
        if three_sessions {
            reach
                .borrow_mut()
                .mark("reach: a lane layout of three sessions");
        }
    })
    .settings(campaign_settings("v5 offer", 400))
    .run();
    let reach = reach.borrow();
    println!("v5 offer reach: {reach:?}");
    reach.assert_all_reached();
}
