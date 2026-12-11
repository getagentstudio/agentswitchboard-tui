//! A session read over the link as the screen's observation (R5, R6, R7, R15, R54): the
//! newest page as its history, then the live follow after that page's cut.
//!
//! The observation's cursor counts its own records, oldest first, in one epoch: the
//! session's attachment generation on the link. The Router's own places stay in the Router's
//! bytes. A saved live event is its item's whole body, carried as the Router's exact bytes; an
//! unsaved piece of live text is the Router's follow frame and moves no cursor.
//!
//! Every way the follow can end reaches the screen as its own ending, and none stands in for
//! another: the Router cutting the reader off is `continue`, a position that can no longer be
//! read is `startAgain`, a finished follow is `stop`, a revoked reader is `notAdmitted`, and a
//! lost link (or one whose follow never opened) is `lost`.

use agentstudio_gateway_contract::observation_records::{
    Cursor, EndReason, OrderedRecord, RawRouterFollowFrame, RawRouterItem, SessionObservation,
    TranscriptEvent,
};
use agentstudio_link_core::{FollowEffect, FollowTerminal};
use agentstudio_link_quiche::GatewayOutput;
use agentstudio_link_wire::{FollowEnd, RouterFrame};
use serde::Deserialize;
use serde_json::value::RawValue;

/// Where one observation is: its epoch and the last sequence it gave a record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObservationCursor {
    epoch: u64,
    sequence: u64,
}

impl ObservationCursor {
    /// A fresh observation of a session at `attachment_generation`: nothing given yet.
    pub fn new(attachment_generation: u64) -> Self {
        Self {
            epoch: attachment_generation,
            sequence: 0,
        }
    }

    /// The position of the last record given (sequence 0 before any).
    pub fn current(&self) -> Cursor {
        Cursor {
            epoch: self.epoch,
            sequence: self.sequence,
        }
    }

    fn next(&mut self) -> Cursor {
        self.sequence += 1;
        self.current()
    }

    fn record(&mut self, item: RawRouterItem) -> (Cursor, OrderedRecord) {
        let cursor = self.next();
        let record = OrderedRecord {
            sequence: cursor.sequence,
            event: TranscriptEvent::SessionItem { item },
        };
        (cursor, record)
    }
}

/// The newest page as the observation's history: each item one record, oldest first, then
/// the cut at the last of them.
pub fn history_observations(
    items: Vec<RawRouterItem>,
    cursor: &mut ObservationCursor,
) -> Vec<SessionObservation> {
    let mut observations = Vec::with_capacity(items.len() + 1);
    for item in items {
        let (cursor, record) = cursor.record(item);
        observations.push(SessionObservation::History { cursor, record });
    }
    observations.push(SessionObservation::SnapshotEnd(cursor.current()));
    observations
}

/// What one link output means for the observation following its session.
#[derive(Debug)]
pub enum FollowStep {
    /// Show this to the screen; the follow goes on.
    Show(SessionObservation),
    /// The observation is over, for this reason.
    End(EndReason),
    /// Nothing for the screen (a page's output, a repair the link makes itself).
    Nothing,
}

/// The step for one output the link handed on while the observation follows its session.
pub fn follow_step(output: GatewayOutput, cursor: &mut ObservationCursor) -> FollowStep {
    match output {
        GatewayOutput::LiveEvent { frame, .. } => match saved_item(&frame) {
            Some(item) => {
                let (cursor, record) = cursor.record(item);
                FollowStep::Show(SessionObservation::Live { cursor, record })
            }
            // A saved event the gateway cannot read leaves what the screen holds unable to
            // carry on: it reads the session again from its newest page.
            None => FollowStep::End(EndReason::StartAgain),
        },
        GatewayOutput::LivePiece { frame } => match raw_json(&frame) {
            Some(raw) => FollowStep::Show(SessionObservation::LivePiece {
                frame: RawRouterFollowFrame::from_raw(raw),
            }),
            None => FollowStep::End(EndReason::StartAgain),
        },
        GatewayOutput::FollowEnded(end) => FollowStep::End(follow_ending(end)),
        GatewayOutput::Follow(FollowEffect::Ended(FollowTerminal::Ended(end))) => {
            FollowStep::End(follow_ending(end))
        }
        // The follow never opened, across every connection the link tried: the link, not
        // the session, failed.
        GatewayOutput::Follow(FollowEffect::Ended(FollowTerminal::OpeningFailed))
        | GatewayOutput::ConnectionLost { .. }
        | GatewayOutput::PeerIdentityNotCurrent { .. } => FollowStep::End(EndReason::Lost),
        GatewayOutput::WorkspaceTicketRefused { .. } => FollowStep::End(EndReason::NotAdmitted),
        GatewayOutput::HelloAccepted { .. }
        | GatewayOutput::ControlRefused(_)
        | GatewayOutput::PagePublished { .. }
        | GatewayOutput::PageEnded { .. }
        | GatewayOutput::PageAskRefused { .. }
        | GatewayOutput::Follow(_)
        | GatewayOutput::FrameRefused(_)
        | GatewayOutput::PeerProved { .. }
        | GatewayOutput::IntroductionRefused { .. }
        | GatewayOutput::WorkspaceTicketAccepted { .. }
        | GatewayOutput::CommandReply { .. }
        | GatewayOutput::CommandStreamFailed { .. } => FollowStep::Nothing,
    }
}

/// The screen's ending for the follow's own ending on the link.
pub fn follow_ending(end: FollowEnd) -> EndReason {
    match end {
        FollowEnd::Continue => EndReason::Continue,
        FollowEnd::StartAgain => EndReason::StartAgain,
        FollowEnd::Stop => EndReason::Stop,
        FollowEnd::NotAdmitted => EndReason::NotAdmitted,
    }
}

fn raw_json(frame: &RouterFrame) -> Option<Box<RawValue>> {
    let text = std::str::from_utf8(frame.as_bytes()).ok()?;
    RawValue::from_string(text.to_owned()).ok()
}

/// The item a saved live event carries: the Router's `event` follow frame holds one saved
/// record, whose payload in this read-contract revision is always an item's whole body.
fn saved_item(frame: &RouterFrame) -> Option<RawRouterItem> {
    #[derive(Deserialize)]
    struct EventFrame<'frame> {
        kind: &'frame str,
        #[serde(borrow)]
        record: SavedRecord<'frame>,
    }
    #[derive(Deserialize)]
    struct SavedRecord<'frame> {
        #[serde(borrow)]
        payload: SavedPayload<'frame>,
    }
    #[derive(Deserialize)]
    struct SavedPayload<'frame> {
        kind: &'frame str,
        #[serde(borrow)]
        item: &'frame RawValue,
    }
    let text = std::str::from_utf8(frame.as_bytes()).ok()?;
    let event: EventFrame<'_> = serde_json::from_str(text).ok()?;
    if event.kind != "event" || event.record.payload.kind != "item" {
        return None;
    }
    Some(RawRouterItem::from_raw(
        event.record.payload.item.to_owned(),
    ))
}

#[cfg(test)]
#[path = "link_follow_observations_test.rs"]
mod tests;
