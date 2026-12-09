//! A reference model of the derived copy's documented rules (`R34`, `R36`, `A22`, `A23`), kept
//! apart from `SessionCopyCache` so the model-based campaign compares two independent accounts:
//! - a session copy opens on first touch with a new generation and closes on its last detach;
//! - per session, the oldest unsent items go first, then retained changes (range turns dirty);
//! - across sessions, whole least-recently-touched copies other than the one just written go;
//! - a retained change past the `A23` bound turns the range dirty and drops every retained change.

use std::collections::BTreeMap;

use super::copy_cache::{CopyCounters, CopyLimits};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ModelItem {
    pub(crate) id: String,
    pub(crate) place: u64,
    pub(crate) bytes: u64,
    pub(crate) raw: String,
}

#[derive(Clone, Debug)]
pub(crate) struct ModelPin {
    pub(crate) pin_id: String,
    pub(crate) as_of: u64,
    pub(crate) newest_place: u64,
    pub(crate) loaded_oldest: Option<u64>,
    /// Newest first.
    pub(crate) unsent: Vec<ModelItem>,
    pub(crate) source_exhausted: bool,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ModelCopy {
    pub(crate) generation: u64,
    last_used: u64,
    attachments: u32,
    pub(crate) pin: Option<ModelPin>,
    pub(crate) unloaded: BTreeMap<String, (u64, ModelItem)>,
    pub(crate) dirty: bool,
    pub(crate) in_flight: u64,
}

impl ModelCopy {
    fn bytes(&self) -> u64 {
        let unsent: u64 = self
            .pin
            .iter()
            .flat_map(|pin| &pin.unsent)
            .map(|item| item.bytes)
            .sum();
        unsent + self.unloaded_bytes() + self.in_flight
    }

    fn unloaded_bytes(&self) -> u64 {
        self.unloaded.values().map(|(_, item)| item.bytes).sum()
    }
}

/// What one live change did to the model copy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LiveFate {
    NoPin,
    OutsidePin,
    OnScreen,
    FoldedIntoUnsent,
    Retained,
    RangeDirty,
}

/// Bound enforcement events, for reach.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct BoundEvents {
    pub(crate) trimmed_unsent: bool,
    pub(crate) session_overflow_dirty: bool,
    pub(crate) evicted: bool,
}

#[derive(Debug)]
pub(crate) struct ModelCache {
    limits: CopyLimits,
    pub(crate) sessions: BTreeMap<usize, ModelCopy>,
    next_generation: u64,
    clock: u64,
    peak: u64,
    dirty_marked: u64,
}

impl ModelCache {
    pub(crate) fn new(limits: CopyLimits) -> Self {
        Self {
            limits,
            sessions: BTreeMap::new(),
            next_generation: 0,
            clock: 0,
            peak: 0,
            dirty_marked: 0,
        }
    }

    pub(crate) fn counters(&self) -> CopyCounters {
        CopyCounters {
            copy_bytes_current: self.total(),
            copy_bytes_peak: self.peak,
            unloaded_changes_current: self
                .sessions
                .values()
                .map(|copy| copy.unloaded.len() as u64)
                .sum(),
            dirty_ranges_marked_total: self.dirty_marked,
            sessions_cached: self.sessions.len() as u64,
        }
    }

    fn total(&self) -> u64 {
        self.sessions.values().map(ModelCopy::bytes).sum()
    }

    /// Touch a session (a read begins or an attachment opens); returns its generation.
    pub(crate) fn touch(&mut self, session: usize) -> u64 {
        self.clock += 1;
        let clock = self.clock;
        if !self.sessions.contains_key(&session) {
            self.next_generation += 1;
            let copy = ModelCopy {
                generation: self.next_generation,
                ..ModelCopy::default()
            };
            self.sessions.insert(session, copy);
        }
        let copy = self.sessions.entry(session).or_default();
        copy.last_used = clock;
        copy.generation
    }

    pub(crate) fn attach(&mut self, session: usize) {
        self.touch(session);
        if let Some(copy) = self.sessions.get_mut(&session) {
            copy.attachments += 1;
        }
    }

    /// Returns whether the copy closed.
    pub(crate) fn detach(&mut self, session: usize) -> bool {
        let close = self.sessions.get_mut(&session).is_some_and(|copy| {
            copy.attachments = copy.attachments.saturating_sub(1);
            copy.attachments == 0
        });
        if close {
            self.sessions.remove(&session);
        }
        close
    }

    pub(crate) fn live(&mut self, session: usize, generation: u64) -> Option<&mut ModelCopy> {
        self.sessions
            .get_mut(&session)
            .filter(|copy| copy.generation == generation)
    }

    pub(crate) fn charge(&mut self, session: usize, generation: u64, bytes: u64) -> u64 {
        let charged = match self.live(session, generation) {
            Some(copy) => {
                copy.in_flight += bytes;
                bytes
            }
            None => 0,
        };
        self.peak = self.peak.max(self.total());
        charged
    }

    pub(crate) fn release(&mut self, session: usize, generation: u64, bytes: u64) {
        if let Some(copy) = self.live(session, generation) {
            copy.in_flight = copy.in_flight.saturating_sub(bytes);
        }
    }

    pub(crate) fn apply_live(
        &mut self,
        session: usize,
        sequence: u64,
        item: ModelItem,
    ) -> LiveFate {
        let limits = self.limits;
        let Some(copy) = self.sessions.get_mut(&session) else {
            return LiveFate::NoPin;
        };
        let Some(pin) = copy.pin.as_mut() else {
            return LiveFate::NoPin;
        };
        if sequence <= pin.as_of || item.place > pin.newest_place {
            return LiveFate::OutsidePin;
        }
        if pin.loaded_oldest.is_some_and(|oldest| item.place >= oldest) {
            return LiveFate::OnScreen;
        }
        // A change to an item not on screen is always retained: the overread copy that may also
        // carry it can be trimmed, and the source re-read is as of the pin.
        let folded = match pin.unsent.iter_mut().find(|unsent| unsent.id == item.id) {
            Some(unsent) => {
                *unsent = item.clone();
                true
            }
            None => false,
        };
        copy.unloaded.insert(item.id.clone(), (sequence, item));
        let over = copy.unloaded.len() as u64 > limits.unloaded_changes
            || copy.unloaded_bytes() > limits.unloaded_change_bytes;
        if over {
            copy.unloaded.clear();
            copy.dirty = true;
            self.dirty_marked += 1;
        }
        self.enforce(session);
        match (over, folded) {
            (true, _) => LiveFate::RangeDirty,
            (false, true) => LiveFate::FoldedIntoUnsent,
            (false, false) => LiveFate::Retained,
        }
    }

    /// The per-session bound, then the global bound sparing `session`.
    pub(crate) fn enforce(&mut self, session: usize) -> BoundEvents {
        let mut events = BoundEvents::default();
        let limits = self.limits;
        if let Some(copy) = self.sessions.get_mut(&session) {
            while copy.bytes() > limits.session_bytes {
                let Some(pin) = copy.pin.as_mut() else { break };
                if pin.unsent.pop().is_none() {
                    break;
                }
                pin.source_exhausted = false;
                events.trimmed_unsent = true;
            }
            if copy.bytes() > limits.session_bytes {
                copy.unloaded.clear();
                copy.dirty = true;
                self.dirty_marked += 1;
                events.session_overflow_dirty = true;
            }
        }
        while self.total() > limits.global_bytes {
            let victim = self
                .sessions
                .iter()
                .filter(|(key, _)| **key != session)
                .min_by_key(|(_, copy)| copy.last_used)
                .map(|(key, _)| *key);
            let Some(victim) = victim else { break };
            self.sessions.remove(&victim);
            events.evicted = true;
        }
        self.peak = self.peak.max(self.total());
        events
    }
}
