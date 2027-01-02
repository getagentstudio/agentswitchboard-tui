//! A session read over the link as the screen's observation (R5, R6, R7, R15, R54): the
//! newest page as its history, then the live follow after that page's cut.
//!
//! The observation's cursor counts its own records, oldest first, in one epoch: the
//! session's attachment generation on the link. The Router's own places stay in the Router's
//! bytes. A saved live item is its item's whole body, carried as the Router's exact bytes; a
//! read-only receipt step carries no content; an unsaved piece of live
//! text is the Router's follow frame and moves no cursor.
//!
//! Every way the follow can end reaches the screen as its own ending, and none stands in for
//! another: the Router cutting the reader off is `continue`, a position that can no longer be
//! read is `startAgain`, a finished follow is `stop`, a revoked reader is `notAdmitted`, and a
//! lost link (or one whose follow never opened) is `lost`.

use agentstudio_gateway_contract::observation_records::{
    Cursor, EndReason, OrderedRecord, QueuePauseReason, RawRouterFollowFrame, RawRouterItem,
    SessionObservation, TranscriptEvent, TurnActivity, WaitingPromptState, WaitingPromptSummary,
};
use agentstudio_link_core::GatewayOutput;
use agentstudio_link_core::{FollowEffect, FollowTerminal};
use agentstudio_link_wire::{FollowEnd, RouterFrame};
use serde::Deserialize;
use serde_json::value::RawValue;
use switchboard_session_payloads::{CommandReceiptState, CommandReceiptStatus};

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

    pub(super) fn live(&mut self, event: TranscriptEvent) -> SessionObservation {
        let cursor = self.next();
        SessionObservation::Live {
            cursor,
            record: OrderedRecord {
                sequence: cursor.sequence,
                event,
            },
        }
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
    open_turn_id: Option<String>,
    cursor: &mut ObservationCursor,
) -> Vec<SessionObservation> {
    let mut observations = Vec::with_capacity(items.len() + 2);
    for item in items {
        let (cursor, record) = cursor.record(item);
        observations.push(SessionObservation::History { cursor, record });
    }
    let cut = cursor.next();
    observations.push(SessionObservation::History {
        cursor: cut,
        record: OrderedRecord {
            sequence: cut.sequence,
            event: TranscriptEvent::TurnBaseline { open_turn_id },
        },
    });
    observations.push(SessionObservation::SnapshotEnd(cut));
    observations
}

/// What one link output means for the observation following its session.
#[derive(Debug)]
pub enum FollowStep {
    /// Show this to the screen; the follow goes on.
    Show(SessionObservation),
    RefreshQueue,
    /// The observation is over, for this reason.
    End(EndReason),
    /// Nothing for the screen (a page's output, a repair the link makes itself).
    Nothing,
}

/// The step for one output the link handed on while the observation follows its session.
pub fn follow_step(output: GatewayOutput, cursor: &mut ObservationCursor) -> FollowStep {
    match output {
        GatewayOutput::LiveEvent { frame, .. } => match saved_event(&frame) {
            Some(SavedEvent::Item(item)) => {
                let (cursor, record) = cursor.record(item);
                FollowStep::Show(SessionObservation::Live { cursor, record })
            }
            Some(SavedEvent::Redacted) => FollowStep::Nothing,
            Some(SavedEvent::Title(title)) => {
                FollowStep::Show(cursor.live(TranscriptEvent::TitleChanged { title }))
            }
            Some(SavedEvent::Signal(event)) => FollowStep::Show(cursor.live(event)),
            Some(SavedEvent::Receipt(status)) => receipt_step(status, cursor),
            // A saved event the gateway cannot read leaves what the screen holds unable to
            // carry on: it reads the session again from its newest page.
            None => FollowStep::End(EndReason::StartAgain),
        },
        GatewayOutput::LivePiece { frame } => match raw_json(&frame) {
            Some(raw) => {
                match serde_json::from_str::<switchboard_session_calls::FollowFrame>(raw.get()) {
                    Ok(switchboard_session_calls::FollowFrame::WaitingListChanged { .. }) => {
                        FollowStep::RefreshQueue
                    }
                    Ok(switchboard_session_calls::FollowFrame::Baseline {
                        open_turn_id, ..
                    }) => FollowStep::Show(cursor.live(TranscriptEvent::TurnBaseline {
                        open_turn_id: open_turn_id.map(Into::into),
                    })),
                    _ => FollowStep::Show(SessionObservation::LivePiece {
                        frame: RawRouterFollowFrame::from_raw(raw),
                    }),
                }
            }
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
        GatewayOutput::WorkspaceTicketRefused {
            reason: agentstudio_link_wire::TicketRefusalReason::AuthorityUnavailable,
            ..
        } => FollowStep::Nothing,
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

/// What one saved live event is to the observation.
enum SavedEvent {
    /// An item's whole body, carried as the Router's exact bytes.
    Item(RawRouterItem),
    Redacted,
    Title(String),
    Receipt(CommandReceiptStatus),
    Signal(TranscriptEvent),
}

/// The Router's `event` follow frame holds one saved record. Its payload is one of the
/// Router's saved-event kinds: `item` with its `item`, `receiptStep`, `receiptStatus` with
/// its `status` object, or `titleChanged` with its `title` string. Any other kind, or a kind
/// without its field, is an event the gateway cannot read.
fn saved_event(frame: &RouterFrame) -> Option<SavedEvent> {
    #[derive(Deserialize)]
    struct EventFrame<'frame> {
        kind: &'frame str,
        #[serde(borrow)]
        record: SavedRecord<'frame>,
    }
    #[derive(Deserialize)]
    struct SavedRecord<'frame> {
        #[serde(borrow)]
        payload: &'frame RawValue,
    }
    // Serde's tagged enums buffer their content, which a borrowed `RawValue` cannot come
    // from, so each kind's field is read here and required by the kind below.
    #[derive(Deserialize)]
    struct SavedPayload<'frame> {
        kind: &'frame str,
        #[serde(borrow, default)]
        item: Option<&'frame RawValue>,
        #[serde(default)]
        status: Option<CommandReceiptStatus>,
        #[serde(default)]
        title: Option<String>,
    }
    let text = std::str::from_utf8(frame.as_bytes()).ok()?;
    let event: EventFrame<'_> = serde_json::from_str(text).ok()?;
    if event.kind != "event" {
        return None;
    }
    let raw = event.record.payload.get();
    let payload: SavedPayload<'_> = serde_json::from_str(raw).ok()?;
    match payload.kind {
        "item" => payload
            .item
            .map(|item| SavedEvent::Item(RawRouterItem::from_raw(item.to_owned()))),
        "turnChanged" | "approvalsChanged" | "accountStateChanged" => {
            saved_signal(serde_json::from_str(raw).ok()?).map(SavedEvent::Signal)
        }
        "receiptStep" => Some(SavedEvent::Redacted),
        "receiptStatus" => payload.status.map(SavedEvent::Receipt),
        "titleChanged" => payload.title.map(SavedEvent::Title),
        _ => None,
    }
}

/// Read saved lifecycle hints using the pinned Router payload. Item events
/// stay raw so this adapter never rounds a number in an agent's input.
pub fn saved_signal(
    payload: switchboard_session_payloads::SessionEventPayload,
) -> Option<TranscriptEvent> {
    use agentstudio_gateway_contract::observation_records::{TurnLostReason, TurnOutcome};
    use switchboard_session_payloads::{SessionEventPayload as Payload, TurnState};
    match payload {
        Payload::AccountStateChanged { payload } => {
            Some(TranscriptEvent::AccountStateChanged { payload })
        }
        Payload::ApprovalsChanged { .. } => Some(TranscriptEvent::ApprovalsChanged),
        Payload::TurnChanged {
            turn_id,
            state,
            outcome,
        } => {
            let turn_id = turn_id.into();
            Some(match (state, outcome) {
                (TurnState::Running, None) => TranscriptEvent::TurnActivity {
                    turn_id,
                    activity: TurnActivity::Running,
                },
                (TurnState::Running, Some(_)) => return None,
                (_, Some(switchboard_session_payloads::TurnOutcome::Lost)) => {
                    TranscriptEvent::TurnEnded {
                        turn_id,
                        outcome: TurnOutcome::Lost {
                            reason: TurnLostReason::EndNotObservable,
                        },
                    }
                }
                (_, None) => TranscriptEvent::TurnActivity {
                    turn_id,
                    activity: TurnActivity::Ended,
                },
            })
        }
        _ => None,
    }
}

fn receipt_step(status: CommandReceiptStatus, cursor: &mut ObservationCursor) -> FollowStep {
    use CommandReceiptState as State;
    // Receipt status has no prompt body, entry version or order. Take a new
    // authorized queue cut for changes, including removal of a claimed entry.
    match status.state {
        State::Queued
        | State::Paused
        | State::Resumed
        | State::Claimed
        | State::Cancelled
        | State::PulledBack
        | State::Expired
        | State::Retired => FollowStep::RefreshQueue,
        State::Placed | State::SeenAtAgent => {
            let Some(turn) = status.turn_id else {
                return FollowStep::Nothing;
            };
            let activity = TurnActivity::Running;
            FollowStep::Show(cursor.live(TranscriptEvent::TurnActivity {
                turn_id: turn.as_str().to_owned(),
                activity,
            }))
        }
        State::Ended | State::Received | State::Refused | State::FailedBeforeEffect => {
            FollowStep::Nothing
        }
    }
}

pub(super) fn queue_event(
    prompts: Vec<switchboard_session_calls::WaitingPromptSummary>,
    unreadable_waiting: Option<std::num::NonZeroU32>,
) -> TranscriptEvent {
    let mut paused = None;
    let entries = prompts
        .into_iter()
        .map(|prompt| {
            let state = match prompt.state {
                switchboard_session_calls::WaitingPromptState::CannotBeSent => {
                    WaitingPromptState::CannotBeSent
                }
                switchboard_session_calls::WaitingPromptState::MayHaveBeenSent => {
                    WaitingPromptState::MayHaveBeenSent
                }
                switchboard_session_calls::WaitingPromptState::Queued => WaitingPromptState::Queued,
                switchboard_session_calls::WaitingPromptState::Paused => {
                    paused = Some(QueuePauseReason::Unspecified);
                    WaitingPromptState::Paused
                }
            };
            WaitingPromptSummary {
                reason: prompt
                    .reason
                    .and_then(|r| serde_json::to_value(r).ok()?.as_str().map(str::to_owned)),
                entry_id: prompt.request_id.to_string(),
                order: prompt.order,
                version: prompt.version,
                state,
                preview: prompt.preview.text().to_owned(),
            }
        })
        .collect();
    TranscriptEvent::QueueSnapshot {
        entries,
        paused,
        unreadable_waiting,
    }
}

#[cfg(test)]
#[path = "link_follow_observations_test.rs"]
mod tests;
