//! Policy for the focused chat. The adapter owns read generations and catalog data.
#![deny(clippy::wildcard_enum_match_arm)]
use state_machine_core::{
    EventTag, RefusalTag, StateMachine, StateMachineResult, StateTag, Transition, TransitionError,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SessionChoicesState {
    #[default]
    Idle,
    Loading,
    /// Consecutive refused reads since this chat was created, before its first report.
    AdmissionPending(u8),
    Loaded,
    NotLoadedFallback,
    StaleRetained,
    Unavailable(ChoicesUnavailableReason),
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChoicesUnavailableReason {
    CodexDisconnected,
    OlderGateway,
    OlderRouter,
    Refused,
    ReadFailed,
    NoCatalogue,
}
pub type ChoicesNoticeKind = ChoicesUnavailableReason;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChoicesFacts {
    pub loaded: bool,
    pub has_choices: bool,
    pub can_change_settings: bool,
    pub codex_disconnected: bool,
    pub has_fallback_catalog: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChoicesFailureKind {
    /// This focus belongs to a newly created session with no report yet.
    AdmissionPending,
    OlderGateway,
    OlderRouter,
    Refused,
    CodexDisconnected,
    TransportFailed,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionChoicesEvent {
    FocusChanged,
    ReadStarted,
    ReplyReceived(ChoicesFacts),
    FallbackCatalogArrived,
    ReadFailed(ChoicesFailureKind),
    ConnectionLost,
    Reconnected,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionChoicesEffect {
    FetchCapabilities,
    FetchEndpointFallback,
    ScheduleRetry,
    PublishAuthoritative,
    PublishFallback,
    PublishStale,
    ClearNotice,
    PublishNotice(ChoicesNoticeKind),
}

impl StateTag for SessionChoicesState {
    fn state_tag(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Loading => "loading",
            Self::AdmissionPending(_) => "admitting",
            Self::Loaded => "loaded",
            Self::NotLoadedFallback => "fallback",
            Self::StaleRetained => "stale",
            Self::Unavailable(_) => "unavailable",
        }
    }
    fn is_terminal(&self) -> bool {
        false
    }
}
impl EventTag for SessionChoicesEvent {
    fn event_tag(&self) -> &'static str {
        match self {
            Self::FocusChanged => "focus",
            Self::ReadStarted => "read",
            Self::ReplyReceived(_) => "reply",
            Self::FallbackCatalogArrived => "catalog",
            Self::ReadFailed(_) => "failure",
            Self::ConnectionLost => "loss",
            Self::Reconnected => "reconnect",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ChoicesRefusal {}
impl RefusalTag for ChoicesRefusal {
    fn refusal_tag(&self) -> &'static str {
        match *self {}
    }
}

#[derive(Default, Debug)]
pub struct SessionChoices {
    state: SessionChoicesState,
}

use ChoicesUnavailableReason as Reason;
use SessionChoicesEffect::{
    ClearNotice, FetchCapabilities, FetchEndpointFallback, PublishAuthoritative, PublishFallback,
    PublishNotice, PublishStale, ScheduleRetry,
};
use SessionChoicesState::{
    AdmissionPending, Idle, Loaded, Loading, NotLoadedFallback, StaleRetained, Unavailable,
};

impl SessionChoices {
    pub fn state(&self) -> SessionChoicesState {
        self.state
    }
    /// A late completion is harmless once focus or catalog authority has changed.
    pub fn apply(&mut self, event: SessionChoicesEvent) -> Vec<SessionChoicesEffect> {
        let Ok((next, effects)) = Self::transition(&self.state, event) else {
            return vec![];
        };
        self.state = next;
        effects
    }
}

fn unavailable(reason: Reason) -> (SessionChoicesState, Vec<SessionChoicesEffect>) {
    let mut effects = vec![PublishNotice(reason)];
    if reason == Reason::ReadFailed {
        effects.push(ScheduleRetry);
    }
    (Unavailable(reason), effects)
}

macro_rules! edges {
    ($($from:literal => { $($event:literal => [$($to:literal),+]),+ $(,)? }),+ $(,)?)=>{
        &[$($($(Transition{from:$from,event:$event,to:$to,terminal:false},)+)+)+]
    }
}

impl StateMachine for SessionChoices {
    type State = SessionChoicesState;
    type Event = SessionChoicesEvent;
    type Effect = SessionChoicesEffect;
    type Error = ChoicesRefusal;
    fn transition(state: &Self::State, event: Self::Event) -> StateMachineResult<Self> {
        use ChoicesFailureKind as Failure;
        use SessionChoicesEvent as Event;
        let retained = matches!(state, Loaded | StaleRetained);
        Ok(match event {
            Event::FocusChanged => (Idle, vec![ClearNotice]),
            Event::ReadStarted | Event::Reconnected => {
                // Keep the last answer (including any drive block) until replacement.
                let next = match state {
                    Idle | Loading => Loading,
                    AdmissionPending(_) | Loaded | StaleRetained | NotLoadedFallback
                    | Unavailable(_) => *state,
                };
                (next, vec![FetchCapabilities])
            }
            Event::ConnectionLost if retained => (StaleRetained, vec![PublishStale]),
            Event::ConnectionLost => unavailable(Reason::ReadFailed),
            Event::FallbackCatalogArrived if *state == NotLoadedFallback => {
                (NotLoadedFallback, vec![PublishFallback, ClearNotice])
            }
            Event::FallbackCatalogArrived => return Err(TransitionError::Stale),
            Event::ReplyReceived(_) | Event::ReadFailed(_) if *state == Idle => {
                return Err(TransitionError::Stale);
            }
            Event::ReplyReceived(f) if f.codex_disconnected => {
                unavailable(Reason::CodexDisconnected)
            }
            Event::ReplyReceived(f) if f.has_choices => {
                (Loaded, vec![PublishAuthoritative, ClearNotice])
            }
            Event::ReplyReceived(f) if !f.loaded && f.can_change_settings => {
                let action = if f.has_fallback_catalog {
                    PublishFallback
                } else {
                    FetchEndpointFallback
                };
                (NotLoadedFallback, vec![action, ClearNotice])
            }
            Event::ReplyReceived(f) if !f.loaded => unavailable(Reason::Refused),
            Event::ReplyReceived(_) | Event::ReadFailed(Failure::TransportFailed) if retained => {
                (StaleRetained, vec![PublishStale, ScheduleRetry])
            }
            Event::ReplyReceived(_) => unavailable(Reason::NoCatalogue),
            Event::ReadFailed(Failure::AdmissionPending) => match *state {
                Loading => (AdmissionPending(1), vec![ScheduleRetry]),
                AdmissionPending(n) if n < 4 => (AdmissionPending(n + 1), vec![ScheduleRetry]),
                Idle | Loaded | StaleRetained | NotLoadedFallback | Unavailable(_)
                | AdmissionPending(_) => unavailable(Reason::Refused),
            },
            Event::ReadFailed(Failure::OlderGateway) => unavailable(Reason::OlderGateway),
            Event::ReadFailed(Failure::OlderRouter) => unavailable(Reason::OlderRouter),
            Event::ReadFailed(Failure::Refused) => unavailable(Reason::Refused),
            Event::ReadFailed(Failure::CodexDisconnected) => unavailable(Reason::CodexDisconnected),
            Event::ReadFailed(Failure::TransportFailed) => unavailable(Reason::ReadFailed),
        })
    }
    fn transitions() -> &'static [Transition] {
        edges! {
            "idle"=>{"focus"=>["idle"],"read"=>["loading"],"reconnect"=>["loading"],"loss"=>["unavailable"]},
            "loading"=>{"focus"=>["idle"],"read"=>["loading"],"reconnect"=>["loading"],"loss"=>["unavailable"],"reply"=>["loaded","fallback","unavailable"],"failure"=>["admitting","unavailable"]},
            "admitting"=>{"focus"=>["idle"],"read"=>["admitting"],"reconnect"=>["admitting"],"loss"=>["unavailable"],"reply"=>["loaded","fallback","unavailable"],"failure"=>["admitting","unavailable"]},
            "loaded"=>{"focus"=>["idle"],"read"=>["loaded"],"reconnect"=>["loaded"],"loss"=>["stale"],"reply"=>["loaded","fallback","unavailable","stale"],"failure"=>["unavailable","stale"]},
            "fallback"=>{"focus"=>["idle"],"read"=>["fallback"],"reconnect"=>["fallback"],"loss"=>["unavailable"],"reply"=>["loaded","fallback","unavailable"],"failure"=>["unavailable"],"catalog"=>["fallback"]},
            "stale"=>{"focus"=>["idle"],"read"=>["stale"],"reconnect"=>["stale"],"loss"=>["stale"],"reply"=>["loaded","fallback","unavailable","stale"],"failure"=>["unavailable","stale"]},
            "unavailable"=>{"focus"=>["idle"],"read"=>["unavailable"],"reconnect"=>["unavailable"],"loss"=>["unavailable"],"reply"=>["loaded","fallback","unavailable"],"failure"=>["unavailable"]},
        }
    }
}

#[cfg(test)]
#[path = "session_choices_test.rs"]
mod tests;
