//! Hegel campaign for DEL-01 publication order: generated observation streams, driven the way
//! `observation_response` drives `ObservationOrder` (a forwarded item moves the position and
//! joins the emitted run; a cut sets the position). Each frame is drawn with an intent, and the
//! intent alone names the verdict the order must give.

use agentstudio_gateway_contract::observation_records::{EndReason, GapReason, ResultReason};
use hegel::generators as gs;

use super::*;
use crate::session::seeded_campaign::run_seeded_campaign;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Intent {
    FreshItem,
    ReplayThisPhase,
    ReplayEarlierPhase,
    AlteredReplay,
    WrongEpoch,
    UnseenOlder,
    CursorMismatch,
    ResyncRecord,
    CutAtPosition,
    CutElsewhere,
    WrongPhaseFrame,
    GapOrEnd,
    ResultWithReplayedSuffix,
    ResultAltered,
    AfterTerminal,
    PieceAfterCut,
    PieceBeforeCut,
}

fn piece() -> SessionObservation {
    let raw = serde_json::value::RawValue::from_string(
        r#"{"kind":"textAddition","ordinal":"4","itemId":"i","partId":"p","partRevision":1,"fromByte":0,"text":"lo"}"#
            .to_owned(),
    )
    .unwrap();
    SessionObservation::LivePiece {
        frame: agentstudio_gateway_contract::observation_records::RawRouterFollowFrame::from_raw(
            raw,
        ),
    }
}

#[derive(Debug, Eq, PartialEq)]
enum Verdict {
    Forward,
    Discard,
    Refused(SourceRefusal),
    NotAllowed,
}

fn record(sequence: u64, id: &str) -> OrderedRecord {
    OrderedRecord {
        sequence,
        event: TranscriptEvent::ItemCompleted {
            item_id: id.to_owned(),
        },
    }
}

fn label(intent: Intent) -> &'static str {
    match intent {
        Intent::FreshItem => "fresh item forwarded",
        Intent::ReplayThisPhase => "identical replay in its phase discarded",
        Intent::ReplayEarlierPhase => "history replayed after the cut refused",
        Intent::AlteredReplay => "altered replay refused",
        Intent::WrongEpoch => "wrong epoch refused",
        Intent::UnseenOlder => "unseen older position refused",
        Intent::CursorMismatch => "cursor and record disagreeing refused",
        Intent::ResyncRecord => "resync record refused",
        Intent::CutAtPosition => "cut at the position opened live",
        Intent::CutElsewhere => "cut elsewhere refused",
        Intent::WrongPhaseFrame => "frame in the wrong phase not allowed",
        Intent::GapOrEnd => "gap or end closed the stream",
        Intent::ResultWithReplayedSuffix => "result with replayed suffix closed the stream",
        Intent::ResultAltered => "result altering an emitted record refused",
        Intent::AfterTerminal => "frame after the terminal not allowed",
        Intent::PieceAfterCut => "live piece after the cut forwarded without moving",
        Intent::PieceBeforeCut => "live piece before the cut not allowed",
    }
}

const REACH: [&str; 17] = [
    "live piece after the cut forwarded without moving",
    "live piece before the cut not allowed",
    "fresh item forwarded",
    "identical replay in its phase discarded",
    "history replayed after the cut refused",
    "altered replay refused",
    "wrong epoch refused",
    "unseen older position refused",
    "cursor and record disagreeing refused",
    "resync record refused",
    "cut at the position opened live",
    "cut elsewhere refused",
    "frame in the wrong phase not allowed",
    "gap or end closed the stream",
    "result with replayed suffix closed the stream",
    "result altering an emitted record refused",
    "frame after the terminal not allowed",
];

/// The stream as the response driver holds it.
struct Driver {
    epoch: u64,
    phase: ObservationPhase,
    position: Option<Cursor>,
    emitted: Vec<OrderedRecord>,
}

impl Driver {
    fn next_sequence(&self, case: &hegel::TestCase) -> u64 {
        let gap = case.draw(gs::integers::<u64>().min_value(1).max_value(3));
        self.position.map_or(0, |position| position.sequence) + gap
    }

    fn cursor(&self, sequence: u64) -> Cursor {
        Cursor {
            epoch: self.epoch,
            sequence,
        }
    }

    fn item_frame(
        &self,
        cursor: Cursor,
        record: OrderedRecord,
        wrong_phase: bool,
    ) -> SessionObservation {
        let live = matches!(self.phase, ObservationPhase::Live { .. }) != wrong_phase;
        if live {
            SessionObservation::Live { cursor, record }
        } else {
            SessionObservation::History { cursor, record }
        }
    }

    fn history_items(&self) -> usize {
        match self.phase {
            ObservationPhase::Live { history_items } => history_items,
            ObservationPhase::History | ObservationPhase::Terminal => 0,
        }
    }

    fn unseen_older(&self) -> Vec<u64> {
        let through = self.position.map_or(0, |position| position.sequence);
        (1..=through)
            .filter(|sequence| {
                self.emitted
                    .iter()
                    .all(|record| record.sequence != *sequence)
            })
            .collect()
    }

    fn intents(&self) -> Vec<Intent> {
        if matches!(self.phase, ObservationPhase::Terminal) {
            return vec![Intent::AfterTerminal];
        }
        let live = matches!(self.phase, ObservationPhase::Live { .. });
        // Fresh items and cuts build the history the replay and position faults need, so they
        // are listed more than once to be drawn more often.
        let mut intents = vec![
            Intent::FreshItem,
            Intent::FreshItem,
            Intent::FreshItem,
            Intent::CursorMismatch,
            Intent::ResyncRecord,
            Intent::WrongPhaseFrame,
            Intent::GapOrEnd,
            Intent::ResultWithReplayedSuffix,
        ];
        if !self.emitted.is_empty() {
            intents.extend([Intent::AlteredReplay, Intent::ResultAltered]);
        }
        if self.emitted.len() > self.history_items() {
            intents.push(Intent::ReplayThisPhase);
        }
        if live && self.history_items() > 0 {
            intents.extend([Intent::ReplayEarlierPhase, Intent::ReplayEarlierPhase]);
        }
        if self.position.is_some() {
            intents.push(Intent::WrongEpoch);
        }
        if !self.unseen_older().is_empty() {
            intents.push(Intent::UnseenOlder);
        }
        if live {
            intents.push(Intent::PieceAfterCut);
        } else {
            intents.extend([
                Intent::CutAtPosition,
                Intent::CutAtPosition,
                Intent::CutElsewhere,
                Intent::PieceBeforeCut,
            ]);
        }
        intents
    }

    /// Draw a frame for `intent` and the verdict that intent requires.
    fn draw_frame(&self, case: &hegel::TestCase, intent: Intent) -> (SessionObservation, Verdict) {
        let refused = Verdict::Refused;
        let pick = |range: std::ops::Range<usize>| {
            let at = case.draw(
                gs::integers::<usize>()
                    .min_value(range.start)
                    .max_value(range.end - 1),
            );
            self.emitted.get(at).cloned().unwrap()
        };
        match intent {
            Intent::FreshItem => {
                let sequence = self.next_sequence(case);
                let frame = self.item_frame(
                    self.cursor(sequence),
                    record(sequence, &format!("m{sequence}")),
                    false,
                );
                (frame, Verdict::Forward)
            }
            Intent::ReplayThisPhase | Intent::ReplayEarlierPhase | Intent::AlteredReplay => {
                let range = if intent == Intent::ReplayThisPhase {
                    self.history_items()..self.emitted.len()
                } else if intent == Intent::ReplayEarlierPhase {
                    0..self.history_items()
                } else {
                    0..self.emitted.len()
                };
                let mut prior = pick(range);
                let verdict = if intent == Intent::ReplayThisPhase {
                    Verdict::Discard
                } else {
                    refused(SourceRefusal::DivergentReplay)
                };
                if intent == Intent::AlteredReplay {
                    prior = record(prior.sequence, "altered");
                }
                (
                    self.item_frame(self.cursor(prior.sequence), prior, false),
                    verdict,
                )
            }
            Intent::WrongEpoch => {
                let sequence = self.next_sequence(case);
                let cursor = Cursor {
                    epoch: self.epoch + 1,
                    sequence,
                };
                let frame = self.item_frame(cursor, record(sequence, "elsewhere"), false);
                (frame, refused(SourceRefusal::WrongEpoch))
            }
            Intent::UnseenOlder => {
                let sequence = case.draw(gs::sampled_from(self.unseen_older()));
                let frame =
                    self.item_frame(self.cursor(sequence), record(sequence, "unseen"), false);
                (frame, refused(SourceRefusal::InvalidPosition))
            }
            Intent::CursorMismatch => {
                let sequence = self.next_sequence(case);
                let frame =
                    self.item_frame(self.cursor(sequence), record(sequence + 1, "skewed"), false);
                (frame, refused(SourceRefusal::InvalidRecord))
            }
            Intent::ResyncRecord => {
                let sequence = self.next_sequence(case);
                let resync = OrderedRecord {
                    sequence,
                    event: TranscriptEvent::ResyncRequired {
                        replay_epoch: self.epoch,
                    },
                };
                (
                    self.item_frame(self.cursor(sequence), resync, false),
                    refused(SourceRefusal::InvalidRecord),
                )
            }
            Intent::CutAtPosition => {
                let cut = self.position.unwrap_or(self.cursor(0));
                (SessionObservation::SnapshotEnd(cut), Verdict::Forward)
            }
            Intent::CutElsewhere => {
                let cut = self.cursor(self.next_sequence(case));
                (
                    SessionObservation::SnapshotEnd(cut),
                    refused(SourceRefusal::InvalidPosition),
                )
            }
            Intent::WrongPhaseFrame => {
                let sequence = self.next_sequence(case);
                let live = matches!(self.phase, ObservationPhase::Live { .. });
                let frame = if live && case.draw(gs::booleans()) {
                    SessionObservation::SnapshotEnd(self.cursor(sequence))
                } else {
                    self.item_frame(self.cursor(sequence), record(sequence, "misplaced"), true)
                };
                (frame, Verdict::NotAllowed)
            }
            Intent::GapOrEnd => {
                let frame = if case.draw(gs::booleans()) {
                    SessionObservation::Gap {
                        cursor: self.cursor(self.next_sequence(case)),
                        reason: GapReason::Lag,
                    }
                } else {
                    SessionObservation::Ended(EndReason::Completed)
                };
                (frame, Verdict::Forward)
            }
            Intent::ResultWithReplayedSuffix | Intent::ResultAltered => {
                let replayed = case.draw(gs::integers::<usize>().max_value(self.emitted.len()));
                let mut records: Vec<OrderedRecord> = self
                    .emitted
                    .iter()
                    .skip(self.emitted.len() - replayed)
                    .cloned()
                    .collect();
                let verdict = if intent == Intent::ResultAltered {
                    let prior = pick(0..self.emitted.len());
                    records = vec![record(prior.sequence, "altered")];
                    refused(SourceRefusal::DivergentReplay)
                } else {
                    let mut next = self.next_sequence(case);
                    for _ in 0..case.draw(gs::integers::<usize>().max_value(3)) {
                        records.push(record(next, &format!("m{next}")));
                        next += case.draw(gs::integers::<u64>().min_value(1).max_value(3));
                    }
                    Verdict::Forward
                };
                let frame = SessionObservation::Result {
                    epoch: self.epoch,
                    reason: ResultReason::DeadlineReached,
                    records,
                };
                (frame, verdict)
            }
            Intent::AfterTerminal => (
                SessionObservation::Ended(EndReason::Closed),
                Verdict::NotAllowed,
            ),
            Intent::PieceAfterCut => (piece(), Verdict::Forward),
            Intent::PieceBeforeCut => (piece(), Verdict::NotAllowed),
        }
    }

    /// Apply the transition as the response driver does; return the verdict it gave.
    fn apply(&mut self, frame: &SessionObservation) -> Verdict {
        let arrival = SourceArrival {
            observation: frame,
            position: self.position,
            emitted: &self.emitted,
        };
        match ObservationOrder::transition(&self.phase, arrival) {
            Ok((next, effects)) => {
                let verdict = match effects.as_slice() {
                    [SourceEffect::Forward] => Verdict::Forward,
                    [SourceEffect::DiscardReplay] => Verdict::Discard,
                    other => panic!("one effect per arrival, got {other:?}"),
                };
                if verdict == Verdict::Forward {
                    match frame {
                        SessionObservation::History { cursor, record }
                        | SessionObservation::Live { cursor, record } => {
                            self.position = Some(*cursor);
                            self.emitted.push(record.clone());
                        }
                        SessionObservation::SnapshotEnd(cursor) => self.position = Some(*cursor),
                        SessionObservation::LivePiece { .. }
                        | SessionObservation::Gap { .. }
                        | SessionObservation::Ended(_)
                        | SessionObservation::Result { .. } => {}
                    }
                }
                self.phase = next;
                verdict
            }
            Err(TransitionError::Domain(refusal)) => Verdict::Refused(refusal),
            Err(_) => Verdict::NotAllowed,
        }
    }
}

/// Any stream of fresh items, replays, faults, cuts and terminal frames gets exactly the verdict
/// its intent names; refused frames change nothing; forwarded items keep one epoch and strictly
/// increasing sequences.
#[test]
fn every_arrival_gets_the_verdict_its_intent_names_and_forwarded_items_stay_ordered() {
    run_seeded_campaign("observation order", &REACH, 300, |case, reach| {
        let mut driver = Driver {
            epoch: case.draw(gs::integers::<u64>().min_value(1).max_value(3)),
            phase: ObservationPhase::History,
            position: None,
            emitted: Vec::new(),
        };
        let mut reached = Vec::new();
        for _ in 0..case.draw(gs::integers::<usize>().min_value(1).max_value(30)) {
            let intent = case.draw(gs::sampled_from(driver.intents()));
            let (frame, expected) = driver.draw_frame(case, intent);
            let (position, emitted) = (driver.position, driver.emitted.len());
            let verdict = driver.apply(&frame);
            assert_eq!(
                verdict, expected,
                "{intent:?} gave the wrong verdict for {frame:?}"
            );
            // A piece is not a position: even forwarded, it moves nothing.
            if matches!(
                verdict,
                Verdict::Refused(_) | Verdict::NotAllowed | Verdict::Discard
            ) || intent == Intent::PieceAfterCut
            {
                assert_eq!((driver.position, driver.emitted.len()), (position, emitted));
            }
            assert!(
                driver
                    .emitted
                    .windows(2)
                    .all(|pair| pair[0].sequence < pair[1].sequence)
            );
            reached.push(label(intent));
            if intent == Intent::AfterTerminal {
                break;
            }
        }
        for label in reached {
            reach.mark(label);
        }
    });
}
