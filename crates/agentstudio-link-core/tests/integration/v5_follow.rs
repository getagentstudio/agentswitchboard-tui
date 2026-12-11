//! V5 for the follow machine (M6): live events handed on in order and never
//! repeated; the position moves only on a witness; after any loss the follow
//! resumes after the witnessed position only under certified continuation,
//! and otherwise waits for a new witnessed baseline (R12, R15, R24).
//!
//! The campaign owns a `ReachTracker` across every generated case and ends
//! with `assert_all_reached`; each label is marked after the assertion that
//! decides it. Its seed is printed and replays with `HEGEL_SEED`.

use std::cell::RefCell;
use std::rc::Rc;

use agentstudio_link_core::{
    Coverage, FollowEffect, FollowMachine, FollowState, FollowTerminal, LinkInstant, WitnessAnswer,
    WitnessVerdict,
};
use agentstudio_link_wire::wire_limits::{FOLLOW_FIRST_FRAME_LIMIT, FOLLOW_OPEN_LIMIT};
use agentstudio_link_wire::{EventNumber, FollowEnd, FollowStart};
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::TestCase;
use hegel::generators as gs;

const HISTORY: u64 = 3;
const OPEN_LIMIT_MS: u64 = whole_millis(FOLLOW_OPEN_LIMIT);
const ATTEMPT_LIMIT_MS: u64 = whole_millis(FOLLOW_FIRST_FRAME_LIMIT);

/// A contract limit in whole milliseconds; both are whole seconds.
const fn whole_millis(limit: std::time::Duration) -> u64 {
    limit.as_secs() * 1_000 + limit.subsec_millis() as u64
}

/// Every branch the follow campaign must reach.
const FOLLOW_REACH: &[&str] = &[
    "reach: router numbers skip, not a gap",
    "reach: an event during a re-read is dropped",
    "reach: an event outside an attempt is refused",
    "reach: gap repaired by re-read",
    "reach: repeated frame dropped",
    "reach: witness advances the position",
    "reach: a no or unknown coverage freezes the position",
    "reach: lost report",
    "reach: certified continuation",
    "reach: router cut-off under doubt rebases",
    "reach: follow ended as start again",
    "reach: follow ended as stop",
    "reach: follow ended as not admitted",
    "reach: a piece handed on without moving the position",
    "reach: a piece gap repaired by re-read",
    "reach: a piece during a re-read is dropped",
    "reach: a piece outside an attempt is refused",
    "reach: an ending outside an attempt is refused",
    "reach: reconnect rebases even when certified",
    "reach: a loss after the end is refused",
    "reach: new witnessed baseline",
    "reach: a baseline nobody awaits is refused",
    "reach: follow opening failed across attempts",
    "reach: silent attempt noticed",
    "reach: a quiet attempt heard from is open without a frame",
    "reach: hearing the far end outside an opening changes nothing",
];

/// The rules' view of one follow, kept apart from the machine's fields.
#[derive(Debug)]
struct Oracle {
    /// Every event handed on, across all attempts and baselines.
    handed: Vec<u64>,
    last_handed: u64,
    witnessed: u64,
    /// Since the last baseline: a lost report, a "no" or unknown coverage.
    doubt: bool,
    next_frame: u64,
    phase: Phase,
    now: u64,
    open_started: Option<u64>,
    attempt_started: u64,
    /// The far end was heard since the current attempt was asked for.
    attempt_heard: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Attempt,
    Repairing,
    Waiting,
    AwaitingBaseline,
    Ended,
}

struct FollowLink {
    machine: FollowMachine,
    oracle: Oracle,
    reach: Rc<RefCell<ReachTracker>>,
}

impl FollowLink {
    /// Marks `label` reached; call only after its deciding assertion.
    fn reached(&self, tc: &TestCase, label: &'static str) {
        tc.event(label);
        self.reach.borrow_mut().mark(label);
    }

    fn certified(&self) -> bool {
        !self.oracle.doubt && self.oracle.witnessed == self.oracle.last_handed
    }

    fn at(&self) -> LinkInstant {
        LinkInstant::from_millis(self.oracle.now)
    }

    fn start_attempt(&mut self, position: u64, effect: FollowEffect) {
        assert_eq!(
            effect,
            FollowEffect::OpenAttempt(FollowStart::After {
                position: EventNumber(position)
            })
        );
        self.oracle.phase = Phase::Attempt;
        self.oracle.next_frame = 1;
        self.oracle.attempt_started = self.oracle.now;
        self.oracle.attempt_heard = false;
        if self.oracle.open_started.is_none() {
            self.oracle.open_started = Some(self.oracle.now);
        }
    }
}

#[hegel::state_machine]
impl FollowLink {
    #[rule]
    fn event_in_order(&mut self, tc: TestCase) {
        let skip = tc.draw(gs::integers::<u64>().max_value(3));
        let event = self.oracle.last_handed + 1 + skip;
        let effect = self
            .machine
            .on_event(EventNumber(event), self.oracle.next_frame);
        match self.oracle.phase {
            Phase::Attempt => {
                assert_eq!(effect, FollowEffect::HandOn(EventNumber(event)));
                self.oracle.handed.push(event);
                self.oracle.last_handed = event;
                self.oracle.next_frame += 1;
                self.oracle.open_started = None;
                if skip > 0 {
                    self.reached(&tc, "reach: router numbers skip, not a gap");
                }
            }
            Phase::Repairing => {
                assert_eq!(effect, FollowEffect::Dropped);
                self.reached(&tc, "reach: an event during a re-read is dropped");
            }
            Phase::Waiting | Phase::AwaitingBaseline | Phase::Ended => {
                assert_eq!(effect, FollowEffect::Refused);
                self.reached(&tc, "reach: an event outside an attempt is refused");
            }
        }
    }

    /// An unsaved live-text piece: ordered by the frame count alone, handed
    /// on in an attempt, and never a position (R7, R24).
    #[rule]
    fn piece_of_live_text(&mut self, tc: TestCase) {
        let gap = self.oracle.phase == Phase::Attempt && tc.draw(gs::weighted_booleans(0.2));
        let frame = self.oracle.next_frame + u64::from(gap);
        let effect = self.machine.on_piece(frame);
        match self.oracle.phase {
            Phase::Attempt if gap => {
                assert_eq!(
                    effect,
                    FollowEffect::RereadStretch {
                        after: EventNumber(self.oracle.last_handed)
                    }
                );
                self.oracle.phase = Phase::Repairing;
                self.reached(&tc, "reach: a piece gap repaired by re-read");
            }
            Phase::Attempt => {
                assert_eq!(effect, FollowEffect::HandOnPiece);
                self.oracle.next_frame += 1;
                self.oracle.open_started = None;
                assert_eq!(
                    self.machine.last_handed(),
                    EventNumber(self.oracle.last_handed)
                );
                assert_eq!(self.machine.witnessed(), EventNumber(self.oracle.witnessed));
                self.reached(&tc, "reach: a piece handed on without moving the position");
            }
            Phase::Repairing => {
                assert_eq!(effect, FollowEffect::Dropped);
                self.reached(&tc, "reach: a piece during a re-read is dropped");
            }
            Phase::Waiting | Phase::AwaitingBaseline | Phase::Ended => {
                assert_eq!(effect, FollowEffect::Refused);
                self.reached(&tc, "reach: a piece outside an attempt is refused");
            }
        }
    }

    #[rule]
    fn event_after_a_gap_or_repeat(&mut self, tc: TestCase) {
        tc.assume(self.oracle.phase == Phase::Attempt);
        let gap = tc.draw(gs::booleans());
        let frame = if gap {
            self.oracle.next_frame + 1 + tc.draw(gs::integers::<u64>().max_value(3))
        } else {
            tc.assume(self.oracle.next_frame > 1);
            self.oracle.next_frame - 1
        };
        let effect = self
            .machine
            .on_event(EventNumber(self.oracle.last_handed + 1), frame);
        if gap {
            assert_eq!(
                effect,
                FollowEffect::RereadStretch {
                    after: EventNumber(self.oracle.last_handed)
                }
            );
            self.oracle.phase = Phase::Repairing;
            self.reached(&tc, "reach: gap repaired by re-read");
        } else {
            assert_eq!(effect, FollowEffect::Dropped);
            self.reached(&tc, "reach: repeated frame dropped");
        }
    }

    #[rule]
    fn reread_attempt_opens(&mut self, tc: TestCase) {
        tc.assume(self.oracle.phase == Phase::Repairing);
        assert_eq!(
            self.machine.on_reread_open(self.at()),
            FollowEffect::Accepted
        );
        self.oracle.phase = Phase::Attempt;
        self.oracle.next_frame = 1;
        self.oracle.attempt_started = self.oracle.now;
        self.oracle.attempt_heard = false;
        // The re-read starts at the last handed event: its first frames
        // repeat what was handed on and must be dropped, never shown twice.
        let repeat = self
            .machine
            .on_event(EventNumber(self.oracle.last_handed), 1);
        assert_eq!(repeat, FollowEffect::Dropped);
        self.oracle.next_frame = 2;
        self.oracle.open_started = None;
    }

    #[rule]
    fn witness_answer(&mut self, tc: TestCase) {
        // Half the answers are a well-formed "yes" for a stretch the shim
        // handed on since the witness, so an answer that may advance is
        // reached; the rest range over everything: stale, future, "no",
        // unknown coverage and another history.
        let advanceable = self.oracle.last_handed > self.oracle.witnessed;
        let (through, verdict, coverage, history) = if advanceable && tc.draw(gs::booleans()) {
            let through = tc.draw(
                gs::integers::<u64>()
                    .min_value(self.oracle.witnessed + 1)
                    .max_value(self.oracle.last_handed),
            );
            (through, WitnessVerdict::Yes, Coverage::Known, HISTORY)
        } else {
            let through = tc.draw(gs::integers::<u64>().max_value(self.oracle.last_handed + 3));
            let verdict = tc.draw(gs::sampled_from(vec![
                WitnessVerdict::Yes,
                WitnessVerdict::No,
            ]));
            let coverage = tc.draw(gs::sampled_from(vec![Coverage::Known, Coverage::Unknown]));
            let history = if tc.draw(gs::booleans()) {
                HISTORY
            } else {
                HISTORY + 1
            };
            (through, verdict, coverage, history)
        };
        let before = self.machine.witnessed();
        self.machine.on_witness(WitnessAnswer {
            through: EventNumber(through),
            history,
            coverage,
            verdict,
        });
        let applies = history == HISTORY && self.oracle.phase != Phase::Ended;
        let moves = applies
            && verdict == WitnessVerdict::Yes
            && coverage == Coverage::Known
            && !self.oracle.doubt
            && through > self.oracle.witnessed
            && through <= self.oracle.last_handed;
        let freezes = applies && (verdict == WitnessVerdict::No || coverage == Coverage::Unknown);
        if freezes {
            self.oracle.doubt = true;
        }
        if moves {
            assert_eq!(
                self.machine.witnessed(),
                EventNumber(through),
                "a yes with known coverage and no doubt moves the position to it"
            );
            self.oracle.witnessed = through;
            self.reached(&tc, "reach: witness advances the position");
        } else {
            assert_eq!(
                self.machine.witnessed(),
                before,
                "no advancement without a witness"
            );
            if freezes {
                assert!(!self.machine.is_certified());
                self.reached(&tc, "reach: a no or unknown coverage freezes the position");
            }
        }
    }

    #[rule]
    fn report_lost(&mut self, tc: TestCase) {
        let before = self.machine.witnessed();
        self.machine.on_report_lost();
        self.oracle.doubt = true;
        assert_eq!(self.machine.witnessed(), before);
        assert!(!self.machine.is_certified(), "a lost report ends certainty");
        self.reached(&tc, "reach: lost report");
    }

    #[rule]
    fn router_ends_the_attempt(&mut self, tc: TestCase) {
        let end = tc.draw(gs::sampled_from(vec![
            FollowEnd::Continue,
            FollowEnd::StartAgain,
            FollowEnd::Stop,
            FollowEnd::NotAdmitted,
        ]));
        let effect = self.machine.on_follow_end(end, self.at());
        if !matches!(self.oracle.phase, Phase::Attempt | Phase::Repairing) {
            assert_eq!(effect, FollowEffect::Refused);
            self.reached(&tc, "reach: an ending outside an attempt is refused");
            return;
        }
        match end {
            FollowEnd::Continue if self.certified() => {
                // Never from what was handed on beyond the witness, never
                // from a position before a loss: exactly the witness.
                let position = self.oracle.witnessed;
                self.start_attempt(position, effect);
                self.reached(&tc, "reach: certified continuation");
            }
            FollowEnd::Continue => {
                assert_eq!(effect, FollowEffect::NeedBaseline);
                self.oracle.phase = Phase::AwaitingBaseline;
                self.reached(&tc, "reach: router cut-off under doubt rebases");
            }
            FollowEnd::StartAgain => {
                assert_eq!(effect, FollowEffect::Ended(FollowTerminal::Ended(end)));
                self.oracle.phase = Phase::Ended;
                self.reached(&tc, "reach: follow ended as start again");
            }
            FollowEnd::Stop => {
                assert_eq!(effect, FollowEffect::Ended(FollowTerminal::Ended(end)));
                self.oracle.phase = Phase::Ended;
                self.reached(&tc, "reach: follow ended as stop");
            }
            FollowEnd::NotAdmitted => {
                assert_eq!(effect, FollowEffect::Ended(FollowTerminal::Ended(end)));
                self.oracle.phase = Phase::Ended;
                self.reached(&tc, "reach: follow ended as not admitted");
            }
        }
    }

    #[rule]
    fn link_lost_then_reconnected(&mut self, tc: TestCase) {
        let effect = self.machine.on_link_lost();
        if self.oracle.phase == Phase::Ended {
            assert_eq!(effect, FollowEffect::Refused);
            self.reached(&tc, "reach: a loss after the end is refused");
            return;
        }
        self.oracle.phase = Phase::Waiting;
        if tc.draw(gs::booleans()) {
            // A reconnect is always a new witnessed baseline, however
            // certain the position looked before the loss.
            assert_eq!(self.machine.on_connected(), FollowEffect::NeedBaseline);
            self.oracle.phase = Phase::AwaitingBaseline;
            if self.certified() {
                self.reached(&tc, "reach: reconnect rebases even when certified");
            }
        }
    }

    #[rule]
    fn baseline_witnessed(&mut self, tc: TestCase) {
        let advance = tc.draw(gs::integers::<u64>().max_value(5));
        let cut = self.oracle.last_handed + advance;
        let effect = self
            .machine
            .on_baseline_witnessed(HISTORY, EventNumber(cut), self.at());
        if self.oracle.phase != Phase::AwaitingBaseline {
            assert_eq!(effect, FollowEffect::Refused);
            self.reached(&tc, "reach: a baseline nobody awaits is refused");
            return;
        }
        self.oracle.last_handed = cut;
        self.oracle.witnessed = cut;
        self.oracle.doubt = false;
        self.start_attempt(cut, effect);
        self.reached(&tc, "reach: new witnessed baseline");
    }

    /// The link carried something from the far end after the attempt's ask:
    /// an attempt still waiting for its first frame is open from here (a
    /// quiet session's follow sends nothing), so neither limit ends it.
    #[rule]
    fn far_end_heard(&mut self, tc: TestCase) {
        let opening = self.oracle.phase == Phase::Attempt
            && self.oracle.next_frame == 1
            && !self.oracle.attempt_heard;
        let confirmed = self.machine.on_attempt_heard();
        assert_eq!(confirmed, opening);
        if opening {
            self.oracle.attempt_heard = true;
            self.oracle.open_started = None;
            assert_eq!(self.machine.state(), FollowState::Live);
            assert_eq!(self.machine.next_deadline(), None);
            self.reached(
                &tc,
                "reach: a quiet attempt heard from is open without a frame",
            );
        } else {
            self.reached(
                &tc,
                "reach: hearing the far end outside an opening changes nothing",
            );
        }
    }

    #[rule]
    fn advance_clock(&mut self, tc: TestCase) {
        let step = tc.draw(gs::integers::<u64>().max_value(8_000));
        self.oracle.now += step;
        let effect = self.machine.on_tick(self.at());
        let open_limit = OPEN_LIMIT_MS;
        let attempt_limit = ATTEMPT_LIMIT_MS;
        if self.oracle.phase == Phase::Ended {
            assert_eq!(effect, None);
            return;
        }
        if let Some(started) = self.oracle.open_started
            && self.oracle.now >= started + open_limit
        {
            assert_eq!(
                effect,
                Some(FollowEffect::Ended(FollowTerminal::OpeningFailed))
            );
            self.oracle.phase = Phase::Ended;
            self.reached(&tc, "reach: follow opening failed across attempts");
            return;
        }
        if self.oracle.phase == Phase::Attempt
            && self.oracle.next_frame == 1
            && !self.oracle.attempt_heard
            && self.oracle.now >= self.oracle.attempt_started + attempt_limit
        {
            assert_eq!(effect, Some(FollowEffect::AttemptSilent));
            self.oracle.phase = Phase::Waiting;
            self.reached(&tc, "reach: silent attempt noticed");
            return;
        }
        assert_eq!(effect, None);
    }

    #[invariant(always_run)]
    fn handed_events_are_in_order_once_and_the_position_is_witnessed(&self, _: TestCase) {
        assert!(
            self.oracle
                .handed
                .is_sorted_by(|earlier, later| earlier < later),
            "handed events repeat or go backwards: {:?}",
            self.oracle.handed
        );
        assert_eq!(self.machine.last_handed().0, self.oracle.last_handed);
        assert_eq!(self.machine.witnessed().0, self.oracle.witnessed);
        assert!(self.machine.witnessed() <= self.machine.last_handed());
        assert_eq!(self.machine.is_certified(), self.certified());
        let phase = match self.machine.state() {
            FollowState::Opening { .. } | FollowState::Live => Phase::Attempt,
            FollowState::Repairing { .. } => Phase::Repairing,
            FollowState::Waiting => Phase::Waiting,
            FollowState::AwaitingBaseline => Phase::AwaitingBaseline,
            FollowState::Ended(_) => Phase::Ended,
        };
        assert_eq!(phase, self.oracle.phase);
    }
}

#[test]
fn v5_follow_machine_resumes_only_under_certified_continuation() {
    let reach = Rc::new(RefCell::new(ReachTracker::new(FOLLOW_REACH)));
    hegel::Hegel::new(|tc| {
        let start = tc.draw(gs::integers::<u64>().max_value(100));
        let (machine, effect) =
            FollowMachine::after_baseline(HISTORY, EventNumber(start), LinkInstant::from_millis(0));
        let mut link = FollowLink {
            machine,
            oracle: Oracle {
                handed: Vec::new(),
                last_handed: start,
                witnessed: start,
                doubt: false,
                next_frame: 1,
                phase: Phase::Attempt,
                now: 0,
                open_started: None,
                attempt_started: 0,
                attempt_heard: false,
            },
            reach: Rc::clone(&reach),
        };
        link.start_attempt(start, effect);
        hegel::stateful::machine(link).steps(100).run(tc);
    })
    .settings(campaign_settings("v5 follow", 400))
    .run();
    let reach = reach.borrow();
    println!("v5 follow reach: {reach:?}");
    reach.assert_all_reached();
}
