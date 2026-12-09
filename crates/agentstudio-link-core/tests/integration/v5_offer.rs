//! V5 for the daemon's offer machine (M8): stopped streams first, control
//! first, then the session on the screen (its page gets a turn after at most
//! A29's live offers), then everything else; one piece of history a turn at
//! most 16 KiB; every byte offered once and in order; the applied switch
//! number never goes down; a command changes nothing (R7, R9, R10, R13).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use agentstudio_link_core::OfferMachine;
use agentstudio_link_wire::wire_limits::{LIVE_OFFERS_BEFORE_PAGE_TURN, OFFER_PIECE_BYTES};
use agentstudio_link_wire::{
    OfferClass, ScreenFocus, SessionRef, StreamKind, StreamRefusal, SwitchNumber,
};
use hegel::TestCase;
use hegel::generators as gs;

const CONTROL: u64 = 0;
const LANES: [(u64, LaneRole); 5] = [
    (CONTROL, LaneRole::Control),
    (4, LaneRole::Live('a')),
    (8, LaneRole::Page('a')),
    (12, LaneRole::Live('b')),
    (16, LaneRole::Page('b')),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LaneRole {
    Control,
    Live(char),
    Page(char),
}

fn session(name: char) -> SessionRef {
    SessionRef {
        session_id: name.to_string(),
        history: 1,
    }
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
    oracle: Oracle,
}

impl DaemonOffers {
    fn role(stream_id: u64) -> LaneRole {
        LANES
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
            LaneRole::Control => false,
        }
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
        let (stream_id, role) = tc.draw(gs::sampled_from(LANES.to_vec()));
        let len = match role {
            LaneRole::Page(_) => tc.draw(gs::integers::<usize>().min_value(1).max_value(40_000)),
            _ => tc.draw(gs::integers::<usize>().min_value(1).max_value(64)),
        };
        self.oracle.next_fill = self.oracle.next_fill.wrapping_add(1);
        let bytes: Vec<u8> = (0..len)
            .map(|index| self.oracle.next_fill.wrapping_add(index as u8))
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
        }
    }

    #[rule]
    fn switch(&mut self, tc: TestCase) {
        let number = tc.draw(gs::integers::<u64>().max_value(10));
        let name = tc.draw(gs::sampled_from(vec!['a', 'b']));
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
            tc.event("reach: late lower switch ignored");
        }
    }

    #[rule]
    fn stop(&mut self, tc: TestCase) {
        let (stream_id, role) = tc.draw(gs::sampled_from(LANES.to_vec()));
        tc.assume(role != LaneRole::Control);
        self.machine.stop(stream_id);
        if !self.oracle.closed.contains(&stream_id) {
            self.oracle.stop_pending.insert(stream_id);
        }
    }

    #[rule]
    fn command_stream_opened(&mut self, tc: TestCase) {
        let before = format!("{:?}", self.machine).replace(
            &format!("refused_commands: {}", self.machine.refused_commands()),
            "",
        );
        let refused_before = self.machine.refused_commands();
        let result = self.machine.open_lane(
            100 + tc.draw(gs::integers::<u64>().max_value(10)),
            StreamKind::Command,
            None,
        );
        assert_eq!(result, Err(StreamRefusal::CommandStreamReservedInM3));
        assert_eq!(self.machine.refused_commands(), refused_before + 1);
        let after = format!("{:?}", self.machine).replace(
            &format!("refused_commands: {}", self.machine.refused_commands()),
            "",
        );
        assert_eq!(before, after, "a command changed machine state");
        tc.event("reach: command refused without mutation");
    }

    #[rule]
    fn turn(&mut self, tc: TestCase) {
        let writable: BTreeMap<u64, bool> = LANES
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
        let live = LANES
            .iter()
            .find(|(_, role)| *role == LaneRole::Live(name))
            .map(|(stream_id, _)| *stream_id)
            .unwrap();
        let turns = tc.draw(gs::integers::<u32>().min_value(1).max_value(8));
        let writable: BTreeMap<u64, bool> = LANES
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
        let ready_before: BTreeMap<u64, bool> = LANES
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
            tc.event("reach: stopped stream handled first");
        }

        // Every byte offered is the next unsent byte of its open lane.
        let mut seen_non_control = false;
        let mut history_writes = 0;
        for write in &plan.writes {
            assert!(!self.oracle.closed.contains(&write.stream_id));
            let role = Self::role(write.stream_id);
            let unsent = self.oracle.unsent.get_mut(&write.stream_id).unwrap();
            let expected: Vec<u8> = unsent.drain(..write.bytes.len()).collect();
            assert_eq!(write.bytes, expected, "bytes offered out of order");
            if role == LaneRole::Control {
                assert!(!seen_non_control, "control must go first");
                assert_eq!(write.class, OfferClass::Control);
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
        if ready_before[&CONTROL] {
            assert!(
                self.oracle.unsent[&CONTROL].is_empty(),
                "ready control is drained every turn"
            );
        }

        // The session on the screen comes before everything else.
        let on_screen_ready: Vec<u64> = LANES
            .iter()
            .filter(|(stream_id, role)| ready_before[stream_id] && self.on_screen(*role))
            .map(|(stream_id, _)| *stream_id)
            .collect();
        let non_control = plan
            .writes
            .iter()
            .find(|write| Self::role(write.stream_id) != LaneRole::Control);
        if !on_screen_ready.is_empty() {
            let write = non_control.unwrap();
            assert!(self.on_screen(Self::role(write.stream_id)), "screen first");
        } else {
            let background_ready = LANES
                .iter()
                .any(|(stream_id, role)| *role != LaneRole::Control && ready_before[stream_id]);
            assert_eq!(non_control.is_some(), background_ready);
        }

        // A29: the on-screen page waits at most four live offers.
        let page_waiting = on_screen_ready
            .iter()
            .any(|stream_id| matches!(Self::role(*stream_id), LaneRole::Page(_)));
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
            tc.event("reach: page waited four live offers");
        }
        if page_offered && waited_before > 0 {
            tc.event("reach: waiting page got its turn");
        }
    }
}

#[hegel::test(test_cases = 400)]
fn v5_offer_machine_orders_offers_and_accepts_no_command(tc: TestCase) {
    let mut machine = OfferMachine::new();
    for (stream_id, role) in LANES {
        let (kind, lane_session) = match role {
            LaneRole::Control => (StreamKind::Control, None),
            LaneRole::Live(name) => (StreamKind::LiveFollow, Some(session(name))),
            LaneRole::Page(name) => (StreamKind::Page, Some(session(name))),
        };
        machine.open_lane(stream_id, kind, lane_session).unwrap();
    }
    let offers = DaemonOffers {
        machine,
        oracle: Oracle::default(),
    };
    hegel::stateful::machine(offers).run(tc);
}
