//! Each editor claims a returned revision once before applying the edit.
use agentstudio_gateway_contract::session_contract::SessionRef;
use state_machine_core::{
    EventTag, RefusalTag, StateMachine, StateMachineResult, StateTag, Transition, TransitionError,
};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Destination {
    Home,
    Provisional(String),
    Chat(SessionRef),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Revision(u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    Writing,
    Held,
    Submitted,
    Uncertain,
    Accepted,
    Refused,
    Returned,
    Restored,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Change {
    Hold,
    Send,
    LoseReply,
    Accept,
    Refuse,
    Return,
    Confirm,
}

impl StateTag for Phase {
    fn state_tag(&self) -> &'static str {
        match self {
            Self::Writing => "writing",
            Self::Held => "held",
            Self::Submitted => "submitted",
            Self::Uncertain => "uncertain",
            Self::Accepted => "accepted",
            Self::Refused => "refused",
            Self::Returned => "returned",
            Self::Restored => "restored",
        }
    }
    fn is_terminal(&self) -> bool {
        matches!(self, Self::Accepted | Self::Restored)
    }
}
impl EventTag for Change {
    fn event_tag(&self) -> &'static str {
        match self {
            Self::Hold => "hold",
            Self::Send => "send",
            Self::LoseReply => "loseReply",
            Self::Accept => "accept",
            Self::Refuse => "refuse",
            Self::Return => "return",
            Self::Confirm => "confirm",
        }
    }
}
enum WritingError {}
impl RefusalTag for WritingError {
    fn refusal_tag(&self) -> &'static str {
        match *self {}
    }
}
struct WritingMachine;
use Change as E;
use Phase as S;
const MOVES: &[(S, E, S)] = &[
    (S::Writing, E::Hold, S::Held),
    (S::Held, E::Send, S::Submitted),
    (S::Submitted, E::LoseReply, S::Uncertain),
    (S::Submitted, E::Accept, S::Accepted),
    (S::Uncertain, E::Accept, S::Accepted),
    (S::Submitted, E::Refuse, S::Refused),
    (S::Uncertain, E::Refuse, S::Refused),
    (S::Refused, E::Return, S::Returned),
    (S::Writing, E::Return, S::Returned),
    (S::Held, E::Return, S::Returned),
    (S::Returned, E::Confirm, S::Restored),
];
impl StateMachine for WritingMachine {
    type State = Phase;
    type Event = Change;
    type Error = WritingError;
    type Effect = ();
    fn transition(state: &Phase, event: Change) -> StateMachineResult<Self> {
        MOVES
            .iter()
            .find(|(from, on, _)| from == state && *on == event)
            .map(|(_, _, to)| (*to, vec![]))
            .ok_or(TransitionError::NotAllowed {
                state: state.state_tag(),
                event: event.event_tag(),
            })
    }
    fn transitions() -> &'static [Transition] {
        static TABLE: std::sync::OnceLock<Vec<Transition>> = std::sync::OnceLock::new();
        TABLE.get_or_init(|| {
            MOVES
                .iter()
                .map(|(from, on, to)| Transition {
                    from: from.state_tag(),
                    event: on.event_tag(),
                    to: to.state_tag(),
                    terminal: to.is_terminal(),
                })
                .collect()
        })
    }
}

#[derive(Clone)]
pub struct Writing {
    pub insertion: Insertion,
    pub revision: Revision,
    pub destination: Destination,
    pub text: String,
    pub operation: Option<String>,
    pub phase: Phase,
    pub reason: Option<String>,
    pub editor: Option<EditorDraft>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Insertion {
    EmptyEditor,
    BeforeTyping,
    AfterPrompt(String),
}

/// Opaque fields belong to the renderer (including paste ranges, files, and cursor).
#[derive(Clone, Debug)]
pub struct EditorDraft {
    pub prompt: serde_json::Value,
    pub cursor: u32,
}

#[derive(Default)]
pub struct WritingBook {
    next: u64,
    records: BTreeMap<Revision, Writing>,
}

impl WritingBook {
    fn begin(&mut self, destination: Destination, text: String) -> Revision {
        self.next += 1;
        let revision = Revision(self.next);
        self.records.insert(
            revision,
            Writing {
                revision,
                destination,
                text,
                operation: None,
                insertion: Insertion::EmptyEditor,
                phase: S::Writing,
                reason: None,
                editor: None,
            },
        );
        revision
    }

    fn change(&mut self, revision: Revision, event: Change) -> bool {
        let Some(row) = self.records.get_mut(&revision) else {
            return false;
        };
        let Ok((next, _)) = WritingMachine::transition(&row.phase, event) else {
            return false;
        };
        row.phase = next;
        if next == S::Restored {
            row.editor = None;
            row.insertion = Insertion::EmptyEditor;
        }
        if matches!(next, S::Accepted | S::Restored) {
            row.text = String::new();
        }
        true
    }

    pub fn park(&mut self, destination: Destination, editor: EditorDraft) -> Option<Revision> {
        let text = editor.prompt.get("text")?.as_str()?;
        if text.is_empty() {
            return None;
        }
        let revision = self.begin(destination, text.into());
        let row = self.records.get_mut(&revision)?;
        row.editor = Some(editor);
        self.change(revision, E::Return).then_some(revision)
    }

    pub fn queue_continuation(&mut self, destination: Destination, first: String, text: String) {
        let provisional = matches!(destination, Destination::Provisional(_));
        let revision = self.begin(destination, text);
        if let Some(row) = self.records.get_mut(&revision) {
            row.insertion = if provisional {
                Insertion::AfterPrompt(first)
            } else {
                Insertion::BeforeTyping
            };
        }
        self.change(revision, E::Return);
    }

    pub fn resolve_provisional(&mut self, id: &str, target: Option<&SessionRef>) {
        for row in self.records.values_mut() {
            if matches!(&row.destination,Destination::Provisional(alias) if alias==id) {
                if let Some(target) = target {
                    row.destination = Destination::Chat(target.clone());
                    row.insertion = Insertion::BeforeTyping;
                } else {
                    row.destination = Destination::Home;
                }
            }
        }
    }

    pub fn queue_text(&mut self, destination: Destination, text: String) {
        let revision = self.begin(destination, text);
        self.change(revision, E::Return);
    }

    pub fn pending(&self, target: &SessionRef, text: &str) -> bool {
        self.records.values().any(|row| {
            matches!(row.phase, S::Submitted | S::Uncertain)
                && matches!(&row.destination,Destination::Chat(owner) if owner==target)
                && row.text == text
        })
    }

    fn operation(&self, destination: &Destination, id: &str) -> Option<Revision> {
        self.records
            .values()
            .find(|r| &r.destination == destination && r.operation.as_deref() == Some(id))
            .map(|r| r.revision)
    }

    pub fn submit(&mut self, target: SessionRef, id: String, text: String) -> bool {
        if self.pending(&target, &text) {
            return false;
        }
        let destination = Destination::Chat(target);
        if self.operation(&destination, &id).is_some() {
            return false;
        }
        let revision = self.begin(destination, text);
        if let Some(row) = self.records.get_mut(&revision) {
            row.operation = Some(id);
        }
        self.change(revision, E::Hold) && self.change(revision, E::Send)
    }

    pub fn settle(&mut self, target: &SessionRef, id: &str, ending: Delivery) {
        let destination = Destination::Chat(target.clone());
        let Some(revision) = self.operation(&destination, id) else {
            return;
        };
        let _ = self.change(
            revision,
            match ending {
                Delivery::Uncertain => E::LoseReply,
                Delivery::Accepted => E::Accept,
                Delivery::Refused => E::Refuse,
            },
        );
    }

    pub fn offer(
        &mut self,
        destination: Destination,
        id: String,
        text: String,
        reason: Option<String>,
    ) -> Option<Revision> {
        if text.is_empty() {
            return None;
        }
        let revision = match self.operation(&destination, &id) {
            Some(revision) if self.records.get(&revision)?.phase == S::Returned => return None,
            Some(revision) => revision,
            None => self.begin(destination, text.clone()),
        };
        if !self.change(revision, E::Return) {
            return None;
        }
        let row = self.records.get_mut(&revision)?;
        row.text = text;
        row.reason = reason;
        row.operation = Some(id);
        Some(revision)
    }

    pub fn waiting(&self, destination: &Destination) -> Option<&Writing> {
        self.records
            .values()
            .filter(|r| r.phase == S::Returned && &r.destination == destination)
            // Remount the editor the person left before offering a queued return.
            .min_by_key(|r| r.editor.is_none())
    }

    pub fn confirmed_operations(&self, target: &SessionRef) -> std::collections::BTreeSet<String> {
        let destination = Destination::Chat(target.clone());
        self.records
            .values()
            .filter(|r| r.destination == destination && r.phase == S::Restored)
            .filter_map(|r| r.operation.clone())
            .collect()
    }

    pub fn confirm(
        &mut self,
        destination: &Destination,
        revision: Revision,
        observed: &str,
    ) -> bool {
        self.waiting(destination)
            .is_some_and(|row| row.revision == revision && row.text == observed)
            && self.change(revision, E::Confirm)
    }
}

pub enum Delivery {
    Uncertain,
    Accepted,
    Refused,
}

#[cfg(test)]
#[path = "writing_book_test.rs"]
mod tests;
