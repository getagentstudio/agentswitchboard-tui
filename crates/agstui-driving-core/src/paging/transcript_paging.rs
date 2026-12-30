//! One transcript request, including all reads needed to regain its boundary.
//! The transport serializes jobs and translates these effects into reads or replies.
use agentstudio_gateway_contract::session_read_wire::StartAgainReason;
use state_machine_core::{
    EventTag, RefusalTag, StateMachine, StateMachineResult, StateTag, Transition, TransitionError,
};

const MAX_RESYNC_STEPS: u8 = 8;

pub struct TranscriptPaging;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TranscriptPagingState {
    #[default]
    Idle,
    FetchingNewest,
    FetchingOlder {
        older_reads: u8,
        resync_taken: bool,
    },
    ResyncingFreshCut {
        older_reads: u8,
    },
    ReplacingHistory {
        older_reads: u8,
    },
    Exhausted,
    BlockedTooLarge,
    Failed(PagingFailure),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TranscriptPagingEvent {
    RequestNewest,
    RequestOlder {
        needs_fresh_cut: bool,
        exhausted: bool,
        blocked_too_large: bool,
    },
    PagePublished {
        satisfied: bool,
        exhausted: bool,
        blocked_too_large: bool,
    },
    StartAgain(StartAgainReason),
    ReplacementPublished,
    MessageTooLarge {
        is_newest: bool,
    },
    Superseded,
    TransportFailed,
    InvalidPage,
    Reset,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TranscriptPagingEffect {
    SendNewest,
    SendReplacementNewest,
    SendOlder,
    RespondReplacement,
    RespondReady,
    RespondEmptyExhausted,
    RespondFailure(PagingFailure),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PagingFailure {
    SessionChanged,
    AttachmentRevoked,
    MessageTooLarge,
    PageUnavailable,
    ResyncExhausted,
    InvalidPage,
}

use TranscriptPagingEffect as Effect;
use TranscriptPagingEvent as Event;
use TranscriptPagingState as State;

impl StateTag for State {
    fn state_tag(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::FetchingNewest => "newest",
            Self::FetchingOlder { .. } => "older",
            Self::ResyncingFreshCut { .. } => "fresh",
            Self::ReplacingHistory { .. } => "replacing",
            Self::Exhausted => "exhausted",
            Self::BlockedTooLarge => "blocked",
            Self::Failed(_) => "failed",
        }
    }

    fn is_terminal(&self) -> bool {
        // Even an exhausted window may be refreshed or detached.
        false
    }
}

impl EventTag for Event {
    fn event_tag(&self) -> &'static str {
        match self {
            Self::RequestNewest => "request_newest",
            Self::RequestOlder { .. } => "request_older",
            Self::PagePublished { .. } => "published",
            Self::StartAgain(reason) if replaces_history(*reason) => "identity_changed",
            Self::StartAgain(_) => "start_again",
            Self::ReplacementPublished => "replacement_published",
            Self::MessageTooLarge { .. } => "too_large",
            Self::Superseded => "superseded",
            Self::TransportFailed => "transport_failed",
            Self::InvalidPage => "invalid",
            Self::Reset => "reset",
        }
    }
}

impl RefusalTag for PagingFailure {
    fn refusal_tag(&self) -> &'static str {
        match self {
            Self::SessionChanged => "session_changed",
            Self::AttachmentRevoked => "attachment_revoked",
            Self::MessageTooLarge => "message_too_large",
            Self::PageUnavailable => "page_unavailable",
            Self::ResyncExhausted => "resync_exhausted",
            Self::InvalidPage => "invalid_page",
        }
    }
}

impl State {
    /// Reset detaches without replying. A refused step leaves the job intact.
    pub fn advance(&mut self, event: Event) -> Option<Effect> {
        if let Ok((next, effects)) = TranscriptPaging::transition(self, event) {
            *self = next;
            return effects.first().copied();
        }
        Some(Effect::RespondFailure(PagingFailure::InvalidPage))
    }
}

fn failure(reason: PagingFailure) -> (State, Effect) {
    (State::Failed(reason), Effect::RespondFailure(reason))
}

const BLOCKED: (State, Effect) = (
    State::BlockedTooLarge,
    Effect::RespondFailure(PagingFailure::MessageTooLarge),
);
const EMPTY: (State, Effect) = (State::Exhausted, Effect::RespondEmptyExhausted);

fn older_read(older_reads: u8, resync_taken: bool) -> (State, Effect) {
    if older_reads >= MAX_RESYNC_STEPS {
        return failure(PagingFailure::ResyncExhausted);
    }
    (
        State::FetchingOlder {
            older_reads: older_reads + 1,
            resync_taken,
        },
        Effect::SendOlder,
    )
}

fn fresh_cut(older_reads: u8) -> (State, Effect) {
    (State::ResyncingFreshCut { older_reads }, Effect::SendNewest)
}

fn replaces_history(reason: StartAgainReason) -> bool {
    match reason {
        StartAgainReason::HistoryReplaced | StartAgainReason::RunRestarted => true,
        StartAgainReason::PinExpired
        | StartAgainReason::RangeDirty
        | StartAgainReason::AttachmentChanged
        | StartAgainReason::PositionUnknown => false,
    }
}

const fn edge(from: &'static str, event: &'static str, to: &'static str) -> Transition {
    Transition {
        from,
        event,
        to,
        terminal: false,
    }
}

impl StateMachine for TranscriptPaging {
    type State = State;
    type Event = Event;
    type Effect = Effect;
    type Error = PagingFailure;

    fn transition(state: &State, event: Event) -> StateMachineResult<Self> {
        use State::{
            BlockedTooLarge, Exhausted, Failed, FetchingNewest, FetchingOlder, Idle,
            ReplacingHistory, ResyncingFreshCut,
        };
        let refused = || TransitionError::NotAllowed {
            state: state.state_tag(),
            event: event.event_tag(),
        };
        let (older_reads, resync_taken) = match *state {
            FetchingNewest => (0, false),
            FetchingOlder {
                older_reads,
                resync_taken,
            } => (older_reads, resync_taken),
            ResyncingFreshCut { older_reads } | ReplacingHistory { older_reads } => {
                (older_reads, true)
            }
            Idle | Exhausted | BlockedTooLarge | Failed(_) => {
                let (next, effect) = match event {
                    Event::Reset => return Ok((Idle, vec![])),
                    Event::RequestNewest => (FetchingNewest, Effect::SendNewest),
                    Event::RequestOlder {
                        needs_fresh_cut,
                        exhausted,
                        blocked_too_large,
                    } => {
                        if *state == Exhausted || exhausted {
                            EMPTY
                        } else if needs_fresh_cut {
                            fresh_cut(0)
                        } else if *state == BlockedTooLarge || blocked_too_large {
                            BLOCKED
                        } else {
                            older_read(0, false)
                        }
                    }
                    Event::StartAgain(_)
                    | Event::ReplacementPublished
                    | Event::PagePublished { .. }
                    | Event::Superseded
                    | Event::MessageTooLarge { .. }
                    | Event::TransportFailed
                    | Event::InvalidPage => return Err(refused()),
                };
                return Ok((next, vec![effect]));
            }
        };

        let (next, effect) = match event {
            Event::Reset => return Ok((Idle, vec![])),
            Event::RequestNewest | Event::RequestOlder { .. } => return Err(refused()),
            Event::StartAgain(reason) if replaces_history(reason) => {
                // An old boundary cannot be answered even if the new positions overlap.
                if resync_taken {
                    (Idle, Effect::RespondReplacement)
                } else {
                    (
                        ReplacingHistory { older_reads },
                        Effect::SendReplacementNewest,
                    )
                }
            }
            Event::StartAgain(_) if resync_taken => failure(PagingFailure::ResyncExhausted),
            Event::StartAgain(_) => fresh_cut(older_reads),
            Event::ReplacementPublished if matches!(state, FetchingOlder { .. }) => {
                return Err(refused());
            }
            Event::ReplacementPublished => (Idle, Effect::RespondReplacement),
            Event::PagePublished { .. } if matches!(state, ReplacingHistory { .. }) => {
                (Idle, Effect::RespondReplacement)
            }
            Event::PagePublished {
                satisfied,
                exhausted,
                blocked_too_large,
            } => {
                // A final page can still contain rows that belong to this request.
                if satisfied {
                    let next = if exhausted {
                        Exhausted
                    } else if blocked_too_large {
                        BlockedTooLarge
                    } else {
                        Idle
                    };
                    (next, Effect::RespondReady)
                } else if exhausted {
                    EMPTY
                } else if blocked_too_large {
                    BLOCKED
                } else {
                    older_read(older_reads, resync_taken)
                }
            }
            Event::MessageTooLarge { .. } => BLOCKED,
            Event::Superseded => failure(PagingFailure::SessionChanged),
            Event::TransportFailed => failure(PagingFailure::PageUnavailable),
            Event::InvalidPage => failure(PagingFailure::InvalidPage),
        };
        Ok((next, vec![effect]))
    }

    fn transitions() -> &'static [Transition] {
        const TRANSITIONS: &[Transition] = &[
            edge("idle", "reset", "idle"),
            edge("idle", "request_newest", "newest"),
            edge("idle", "request_older", "older"),
            edge("idle", "request_older", "fresh"),
            edge("idle", "request_older", "blocked"),
            edge("idle", "request_older", "exhausted"),
            edge("failed", "reset", "idle"),
            edge("failed", "request_newest", "newest"),
            edge("failed", "request_older", "older"),
            edge("failed", "request_older", "fresh"),
            edge("failed", "request_older", "blocked"),
            edge("failed", "request_older", "exhausted"),
            edge("blocked", "reset", "idle"),
            edge("blocked", "request_newest", "newest"),
            edge("blocked", "request_older", "blocked"),
            edge("blocked", "request_older", "fresh"),
            edge("blocked", "request_older", "exhausted"),
            edge("exhausted", "reset", "idle"),
            edge("exhausted", "request_newest", "newest"),
            edge("exhausted", "request_older", "exhausted"),
            edge("newest", "reset", "idle"),
            edge("newest", "published", "idle"),
            edge("newest", "published", "older"),
            edge("newest", "published", "exhausted"),
            edge("newest", "published", "blocked"),
            edge("newest", "start_again", "fresh"),
            edge("newest", "identity_changed", "replacing"),
            edge("newest", "replacement_published", "idle"),
            edge("newest", "too_large", "blocked"),
            edge("newest", "superseded", "failed"),
            edge("newest", "transport_failed", "failed"),
            edge("newest", "invalid", "failed"),
            edge("older", "reset", "idle"),
            edge("older", "published", "idle"),
            edge("older", "published", "older"),
            edge("older", "published", "exhausted"),
            edge("older", "published", "blocked"),
            edge("older", "published", "failed"),
            edge("older", "start_again", "fresh"),
            edge("older", "start_again", "failed"),
            edge("older", "identity_changed", "replacing"),
            edge("older", "identity_changed", "idle"),
            edge("older", "too_large", "blocked"),
            edge("older", "superseded", "failed"),
            edge("older", "transport_failed", "failed"),
            edge("older", "invalid", "failed"),
            edge("fresh", "reset", "idle"),
            edge("fresh", "published", "idle"),
            edge("fresh", "published", "older"),
            edge("fresh", "published", "exhausted"),
            edge("fresh", "published", "blocked"),
            edge("fresh", "published", "failed"),
            edge("fresh", "start_again", "failed"),
            edge("fresh", "identity_changed", "idle"),
            edge("fresh", "replacement_published", "idle"),
            edge("fresh", "too_large", "blocked"),
            edge("fresh", "superseded", "failed"),
            edge("fresh", "transport_failed", "failed"),
            edge("fresh", "invalid", "failed"),
            edge("replacing", "reset", "idle"),
            edge("replacing", "published", "idle"),
            edge("replacing", "replacement_published", "idle"),
            edge("replacing", "identity_changed", "idle"),
            edge("replacing", "start_again", "failed"),
            edge("replacing", "too_large", "blocked"),
            edge("replacing", "superseded", "failed"),
            edge("replacing", "transport_failed", "failed"),
            edge("replacing", "invalid", "failed"),
        ];
        TRANSITIONS
    }
}

#[cfg(test)]
#[path = "transcript_paging_test.rs"]
mod tests;
