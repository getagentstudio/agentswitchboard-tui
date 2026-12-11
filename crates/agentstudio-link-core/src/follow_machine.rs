//! The follow machine (M6): live events in order, repaired or restarted.
//!
//! It owns one live follow's last handed-on event and its own frame count,
//! hands on only the next event in order, and after a loss chooses exactly
//! one of two named outcomes (R15, G03-2):
//!
//! - **certified continuation**: no report was lost, the witnessed position
//!   covers everything handed on, coverage is known and the history matches;
//!   the follow resumes after the witnessed position;
//! - **witnessed rebase**: after a reconnect, a lost report, a "no", or
//!   unknown coverage (even at a matching history), the follow waits for a
//!   new witnessed baseline at the newest cut.
//!
//! The position moves only on a witness ("yes" for a range inside what was
//! handed on); what was handed on or sent is never a position (R24).

use agentstudio_link_wire::wire_limits::{FOLLOW_FIRST_FRAME_LIMIT, FOLLOW_OPEN_LIMIT};
use agentstudio_link_wire::{EventNumber, FollowEnd, FollowStart};

use crate::link_instant::LinkInstant;

/// What the scripted (later, real) plugin reports about a witnessed range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coverage {
    /// The witness covers the complete owned projection at the cut.
    Known,
    /// Some part of the store is not covered; never a position.
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WitnessVerdict {
    Yes,
    No,
}

/// One answer for a witnessed range ending at `through`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WitnessAnswer {
    pub through: EventNumber,
    pub history: u64,
    pub coverage: Coverage,
    pub verdict: WitnessVerdict,
}

/// How a follow is over, from the gateway's side. A lost connection is
/// never one of these: it sends the follow to `Waiting`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FollowTerminal {
    /// The session stream ended it (start again or stop).
    Ended(FollowEnd),
    /// The follow's opening passed its limit in all, across reconnects.
    OpeningFailed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FollowState {
    /// One attempt was asked for and nothing has confirmed it yet: neither a
    /// first frame nor the far end heard on the link after the ask.
    Opening {
        attempt_deadline: LinkInstant,
    },
    /// The attempt is open: it got a frame, or the far end was heard after
    /// the ask (a follow after a page sends nothing until the session
    /// changes). Events arrive in order.
    Live,
    /// A stretch is missing; the gateway reads it again after `after`.
    Repairing {
        after: EventNumber,
    },
    /// The connection is lost (or the attempt went silent); waits for the
    /// next connection.
    Waiting,
    /// A new witnessed baseline is needed before anything later is handed on.
    AwaitingBaseline,
    Ended(FollowTerminal),
}

/// What the gateway does after one step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FollowEffect {
    /// Hand this event on to the shim.
    HandOn(EventNumber),
    /// Hand this unsaved live-text piece on to the shim; the position does
    /// not move (R7, R24).
    HandOnPiece,
    /// Open a follow attempt with this start.
    OpenAttempt(FollowStart),
    /// A break in the follow's own frame count: replace the attempt with a
    /// re-read of the events after `after`.
    RereadStretch {
        after: EventNumber,
    },
    /// The step applied; there is nothing for the gateway to do.
    Accepted,
    /// Ask the shim for a new witnessed baseline at the newest cut.
    NeedBaseline,
    /// The attempt was confirmed neither by a first frame nor by the far end
    /// being heard in time; treat the connection as lost.
    AttemptSilent,
    Ended(FollowTerminal),
    /// A duplicate or old-attempt event, dropped and counted.
    Dropped,
    /// The event does not apply in this state; nothing changed.
    Refused,
}

#[derive(Clone, Debug)]
pub struct FollowMachine {
    history: u64,
    state: FollowState,
    open_deadline: Option<LinkInstant>,
    next_frame_count: u64,
    last_handed: EventNumber,
    witnessed: EventNumber,
    report_lost: bool,
    coverage_unknown: bool,
    frozen: bool,
    refused_events: u64,
    dropped_events: u64,
}

impl FollowMachine {
    /// A follow that starts after a witnessed baseline at `cut`.
    pub fn after_baseline(
        history: u64,
        cut: EventNumber,
        now: LinkInstant,
    ) -> (Self, FollowEffect) {
        let mut machine = Self {
            history,
            state: FollowState::AwaitingBaseline,
            open_deadline: None,
            next_frame_count: 1,
            last_handed: cut,
            witnessed: cut,
            report_lost: false,
            coverage_unknown: false,
            frozen: false,
            refused_events: 0,
            dropped_events: 0,
        };
        let effect = machine.begin_attempt(cut, now);
        (machine, effect)
    }

    pub fn state(&self) -> FollowState {
        self.state
    }

    pub fn history(&self) -> u64 {
        self.history
    }

    /// The last event handed on to the shim.
    pub fn last_handed(&self) -> EventNumber {
        self.last_handed
    }

    /// The position the screen's store was witnessed holding.
    pub fn witnessed(&self) -> EventNumber {
        self.witnessed
    }

    pub fn refused_events(&self) -> u64 {
        self.refused_events
    }

    pub fn dropped_events(&self) -> u64 {
        self.dropped_events
    }

    /// A lost report, a "no" or unknown coverage since the last baseline:
    /// the position is frozen until a new witnessed baseline (R24: answers
    /// for 5 and 7 with none for 6 advance to 5 only).
    fn position_in_doubt(&self) -> bool {
        self.report_lost || self.frozen || self.coverage_unknown
    }

    /// True when a resume now would be a certified continuation.
    pub fn is_certified(&self) -> bool {
        !self.position_in_doubt() && self.witnessed == self.last_handed
    }

    fn begin_attempt(&mut self, position: EventNumber, now: LinkInstant) -> FollowEffect {
        self.next_frame_count = 1;
        self.state = FollowState::Opening {
            attempt_deadline: now.after(FOLLOW_FIRST_FRAME_LIMIT),
        };
        if self.open_deadline.is_none() {
            self.open_deadline = Some(now.after(FOLLOW_OPEN_LIMIT));
        }
        FollowEffect::OpenAttempt(FollowStart::After { position })
    }

    fn refuse(&mut self) -> FollowEffect {
        self.refused_events += 1;
        FollowEffect::Refused
    }

    /// One live event on the current attempt, with the follow's own frame
    /// count for that attempt.
    pub fn on_event(&mut self, event: EventNumber, frame_count: u64) -> FollowEffect {
        match self.state {
            FollowState::Opening { .. } | FollowState::Live => {
                if frame_count < self.next_frame_count {
                    self.dropped_events += 1;
                    return FollowEffect::Dropped;
                }
                if frame_count > self.next_frame_count {
                    // A break in the follow's own count: read the stretch again.
                    self.state = FollowState::Repairing {
                        after: self.last_handed,
                    };
                    return FollowEffect::RereadStretch {
                        after: self.last_handed,
                    };
                }
                self.next_frame_count += 1;
                self.state = FollowState::Live;
                self.open_deadline = None;
                if event > self.last_handed {
                    self.last_handed = event;
                    FollowEffect::HandOn(event)
                } else {
                    // Already handed on (a re-read overlap): never repeated.
                    self.dropped_events += 1;
                    FollowEffect::Dropped
                }
            }
            FollowState::Repairing { .. } => {
                // Events from the attempt being replaced are never shown.
                self.dropped_events += 1;
                FollowEffect::Dropped
            }
            FollowState::Waiting | FollowState::AwaitingBaseline | FollowState::Ended(_) => {
                self.refuse()
            }
        }
    }

    /// One unsaved live-text piece on the current attempt. It has no event
    /// number, so only the follow's own frame count orders it: the next count
    /// is handed on, an old one dropped, and a skipped count is a gap that
    /// reads the stretch again, as for events. It never moves the position:
    /// a re-read's whole open text supersedes every piece before it.
    pub fn on_piece(&mut self, frame_count: u64) -> FollowEffect {
        match self.state {
            FollowState::Opening { .. } | FollowState::Live => {
                if frame_count < self.next_frame_count {
                    self.dropped_events += 1;
                    return FollowEffect::Dropped;
                }
                if frame_count > self.next_frame_count {
                    self.state = FollowState::Repairing {
                        after: self.last_handed,
                    };
                    return FollowEffect::RereadStretch {
                        after: self.last_handed,
                    };
                }
                self.next_frame_count += 1;
                self.state = FollowState::Live;
                self.open_deadline = None;
                FollowEffect::HandOnPiece
            }
            FollowState::Repairing { .. } => {
                self.dropped_events += 1;
                FollowEffect::Dropped
            }
            FollowState::Waiting | FollowState::AwaitingBaseline | FollowState::Ended(_) => {
                self.refuse()
            }
        }
    }

    /// The re-read attempt for a missing stretch is open; its events count
    /// from frame 1 and only events after the last handed on are shown.
    pub fn on_reread_open(&mut self, now: LinkInstant) -> FollowEffect {
        match self.state {
            FollowState::Repairing { .. } => {
                self.next_frame_count = 1;
                self.state = FollowState::Opening {
                    attempt_deadline: now.after(FOLLOW_FIRST_FRAME_LIMIT),
                };
                FollowEffect::Accepted
            }
            _ => self.refuse(),
        }
    }

    /// The far end was heard on the link after this attempt's ask left. The
    /// ask reached a live far end, which ends an attempt it cannot serve
    /// with a named ending, so an opening attempt is now open even with no
    /// frame yet: a quiet session's follow sends nothing until it changes,
    /// and it is never taken for a silent link. Returns whether this
    /// confirmed an opening attempt; in any other state nothing changes.
    pub fn on_attempt_heard(&mut self) -> bool {
        if matches!(self.state, FollowState::Opening { .. }) {
            self.state = FollowState::Live;
            self.open_deadline = None;
            true
        } else {
            false
        }
    }

    /// The session stream ended the attempt with a named ending.
    pub fn on_follow_end(&mut self, end: FollowEnd, now: LinkInstant) -> FollowEffect {
        match self.state {
            FollowState::Opening { .. } | FollowState::Live | FollowState::Repairing { .. } => {
                match end {
                    FollowEnd::Continue if self.is_certified() => {
                        let position = self.witnessed;
                        self.begin_attempt(position, now)
                    }
                    FollowEnd::Continue => {
                        self.state = FollowState::AwaitingBaseline;
                        FollowEffect::NeedBaseline
                    }
                    FollowEnd::StartAgain | FollowEnd::Stop | FollowEnd::NotAdmitted => {
                        let terminal = FollowTerminal::Ended(end);
                        self.state = FollowState::Ended(terminal);
                        FollowEffect::Ended(terminal)
                    }
                }
            }
            _ => self.refuse(),
        }
    }

    /// An answer from the plugin. Only a "yes" with known coverage, for this
    /// history, ahead of the witnessed position and inside what was handed
    /// on, moves the position. A "no" freezes it until a new baseline.
    pub fn on_witness(&mut self, answer: WitnessAnswer) -> FollowEffect {
        if answer.history != self.history || matches!(self.state, FollowState::Ended(_)) {
            return self.refuse();
        }
        match (answer.verdict, answer.coverage) {
            (WitnessVerdict::No, _) => {
                self.frozen = true;
                FollowEffect::Accepted
            }
            (WitnessVerdict::Yes, Coverage::Unknown) => {
                self.coverage_unknown = true;
                FollowEffect::Accepted
            }
            (WitnessVerdict::Yes, Coverage::Known)
                if !self.position_in_doubt()
                    && answer.through > self.witnessed
                    && answer.through <= self.last_handed =>
            {
                self.witnessed = answer.through;
                FollowEffect::Accepted
            }
            (WitnessVerdict::Yes, Coverage::Known) => self.refuse(),
        }
    }

    /// A report the shim sent was lost (no answer within its bound).
    pub fn on_report_lost(&mut self) {
        self.report_lost = true;
    }

    /// The connection is lost: the follow waits for the next one.
    pub fn on_link_lost(&mut self) -> FollowEffect {
        match self.state {
            FollowState::Ended(_) => self.refuse(),
            _ => {
                self.state = FollowState::Waiting;
                FollowEffect::Accepted
            }
        }
    }

    /// A new connection is up. After a reconnect the outcome is always a new
    /// witnessed baseline (R15).
    pub fn on_connected(&mut self) -> FollowEffect {
        match self.state {
            FollowState::Waiting => {
                self.state = FollowState::AwaitingBaseline;
                FollowEffect::NeedBaseline
            }
            _ => self.refuse(),
        }
    }

    /// The shim witnessed a coherent first page at `cut` for `history`.
    pub fn on_baseline_witnessed(
        &mut self,
        history: u64,
        cut: EventNumber,
        now: LinkInstant,
    ) -> FollowEffect {
        match self.state {
            FollowState::AwaitingBaseline => {
                self.history = history;
                self.last_handed = cut;
                self.witnessed = cut;
                self.report_lost = false;
                self.coverage_unknown = false;
                self.frozen = false;
                self.begin_attempt(cut, now)
            }
            _ => self.refuse(),
        }
    }

    /// Advances the clock: a silent attempt and an opening past its limit.
    pub fn on_tick(&mut self, now: LinkInstant) -> Option<FollowEffect> {
        if matches!(self.state, FollowState::Ended(_)) {
            return None;
        }
        if let Some(deadline) = self.open_deadline
            && now.has_reached(deadline)
        {
            let terminal = FollowTerminal::OpeningFailed;
            self.state = FollowState::Ended(terminal);
            return Some(FollowEffect::Ended(terminal));
        }
        if let FollowState::Opening { attempt_deadline } = self.state
            && now.has_reached(attempt_deadline)
        {
            self.state = FollowState::Waiting;
            return Some(FollowEffect::AttemptSilent);
        }
        None
    }

    /// How long until the next clock-driven step, if any.
    pub fn next_deadline(&self) -> Option<LinkInstant> {
        let attempt = match self.state {
            FollowState::Opening { attempt_deadline } => Some(attempt_deadline),
            _ => None,
        };
        match (attempt, self.open_deadline) {
            (Some(attempt), Some(open)) => Some(attempt.min(open)),
            (attempt, open) => attempt.or(open),
        }
    }
}

#[cfg(test)]
#[path = "follow_machine_test.rs"]
mod follow_machine_test;
