//! The editable state belongs to the exact offer, independent of the request dialog.
//! The driving core owns operation IDs and authoritative attempt outcomes.
use super::{Offer, PendingDecision, QuestionForm};
use state_machine_core::{
    EventTag, RefusalTag, StateMachine, StateMachineResult, StateTag, Transition, TransitionError,
};

pub(super) struct RequestState {
    pub offer: Offer,
    pub form: QuestionForm,
    phase: Phase,
}
#[derive(Clone)]
enum Phase {
    Offered,
    Attempt { operation: String, number: u64 },
    Refused(String),
    Ended,
}
impl StateTag for Phase {
    fn state_tag(&self) -> &'static str {
        match self {
            Self::Offered => "offered",
            Self::Attempt { .. } => "attempt",
            Self::Refused(_) => "refused",
            Self::Ended => "ended",
        }
    }
    fn is_terminal(&self) -> bool {
        matches!(self, Self::Ended)
    }
}
#[derive(Clone)]
enum Update {
    Attempt(String, u64),
    Refused(String),
    Correct,
    End,
}
impl EventTag for Update {
    fn event_tag(&self) -> &'static str {
        match self {
            Self::Attempt(..) => "attempt",
            Self::Refused(_) => "refusal",
            Self::Correct => "correct",
            Self::End => "end",
        }
    }
}
enum Rejection {
    StaleAttempt,
}
impl RefusalTag for Rejection {
    fn refusal_tag(&self) -> &'static str {
        "staleAttempt"
    }
}
struct RequestLifecycle;
impl StateMachine for RequestLifecycle {
    type State = Phase;
    type Event = Update;
    type Error = Rejection;
    type Effect = ();
    fn transition(state: &Phase, event: Update) -> StateMachineResult<Self> {
        use Phase::{Attempt, Ended, Offered, Refused};
        let next = match (state, event) {
            (Attempt { operation, number }, Update::Attempt(id, n))
                if id == *operation && n < *number =>
            {
                return Err(TransitionError::Domain(Rejection::StaleAttempt));
            }
            (Offered | Refused(_) | Attempt { .. }, Update::Attempt(operation, number)) => {
                Attempt { operation, number }
            }
            (Offered | Refused(_) | Attempt { .. }, Update::Refused(reason)) => Refused(reason),
            (Offered | Refused(_) | Attempt { .. }, Update::End) => Ended,
            (Refused(_), Update::Correct) => Offered,
            (_, event) => {
                return Err(TransitionError::NotAllowed {
                    state: state.state_tag(),
                    event: event.event_tag(),
                });
            }
        };
        Ok((next, vec![]))
    }
    fn transitions() -> &'static [Transition] {
        const fn edge(
            from: &'static str,
            event: &'static str,
            to: &'static str,
            terminal: bool,
        ) -> Transition {
            Transition {
                from,
                event,
                to,
                terminal,
            }
        }
        const EDGES: &[Transition] = &[
            edge("offered", "attempt", "attempt", false),
            edge("attempt", "attempt", "attempt", false),
            edge("refused", "attempt", "attempt", false),
            edge("offered", "refusal", "refused", false),
            edge("attempt", "refusal", "refused", false),
            edge("refused", "refusal", "refused", false),
            edge("refused", "correct", "offered", false),
            edge("offered", "end", "ended", true),
            edge("attempt", "end", "ended", true),
            edge("refused", "end", "ended", true),
        ];
        EDGES
    }
}
impl RequestState {
    pub fn new(offer: Offer) -> Self {
        Self {
            offer,
            form: QuestionForm::default(),
            phase: Phase::Offered,
        }
    }
    fn update(&mut self, event: Update) {
        if let Ok((next, _)) = RequestLifecycle::transition(&self.phase, event) {
            self.phase = next;
        }
    }
    pub fn end(&mut self) {
        self.update(Update::End);
        self.form = QuestionForm::default();
    }
    pub fn refusal(&self) -> Option<&str> {
        if let Phase::Refused(reason) = &self.phase {
            Some(reason)
        } else {
            None
        }
    }
    pub fn correct(&mut self) {
        self.update(Update::Correct);
    }
    pub fn refuse(&mut self, reason: String) {
        self.update(Update::Refused(reason));
        if self.form.reviewing()
            && let Offer::ProviderQuestion { fields, .. } = &self.offer
        {
            self.form.back(fields);
        }
    }
    pub fn sync(&mut self, pending: Option<&PendingDecision>) {
        if let Some(pending) = pending {
            self.update(Update::Attempt(
                pending.operation_id.clone(),
                pending.attempt,
            ));
        } else if matches!(self.phase, Phase::Attempt { .. }) {
            self.refuse("Decision not saved".into());
        }
    }
}
#[cfg(test)]
#[path = "request_state_test.rs"]
mod tests;
