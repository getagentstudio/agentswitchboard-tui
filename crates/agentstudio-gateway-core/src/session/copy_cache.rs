//! The Gateway's bounded derived copy of open sessions (`R34`, `R36`, `A22`, `A23`).
//!
//! Per session the copy holds what later reads need and nothing else:
//! - items a page read past its cut (unsent), served to the next older page under the same pin;
//! - live changes to items older than what the screen loaded, merged into the older page that
//!   later carries them, because the screen never received them live (R21).
//!
//! Memory is bounded per session and across sessions. Closing a session, evicting it, or
//! retiring a pin drops its bytes at once; a read that completes after its session generation
//! moved on is discarded and never refills the copy.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
};

use agentstudio_gateway_contract::{
    observation_records::RawRouterItem,
    session_contract::SessionRef,
    session_read_wire::{SessionPosition, StartAgainReason},
};

use super::router_item_view::ViewedItem;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CopyLimits {
    /// Candidate `A22`: most copy bytes one open session may hold.
    pub session_bytes: u64,
    /// Candidate `A22`: most copy bytes across open sessions.
    pub global_bytes: u64,
    /// Candidate `A23`: most retained unloaded-item changes before the range turns dirty.
    pub unloaded_changes: u64,
    /// Candidate `A23`: most retained unloaded-change bytes before the range turns dirty.
    pub unloaded_change_bytes: u64,
}

impl CopyLimits {
    pub const CANDIDATE: Self = Self {
        session_bytes: 8 * 1024 * 1024,
        global_bytes: 32 * 1024 * 1024,
        unloaded_changes: 64,
        unloaded_change_bytes: 512 * 1024,
    };
}

impl Default for CopyLimits {
    fn default() -> Self {
        Self::CANDIDATE
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CopyCounters {
    pub copy_bytes_current: u64,
    pub copy_bytes_peak: u64,
    pub unloaded_changes_current: u64,
    pub dirty_ranges_marked_total: u64,
    pub sessions_cached: u64,
}

/// Proof that a read began under one session generation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CopyTicket {
    target: SessionRef,
    generation: u64,
}

/// Unsent items the copy can hand the next older page, and where the source continues.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CopiedRun {
    /// The pinned position the page continues under.
    pub as_of: SessionPosition,
    pub items_newest_first: Vec<ViewedItem>,
    /// The exclusive place to continue the source read from; `None` when the source has
    /// nothing older under this pin.
    pub source_before: Option<u64>,
    pub source_exhausted: bool,
}

/// What a completed read leaves in the copy.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompletedRead {
    pub pin_id: String,
    pub as_of: SessionPosition,
    /// The newest place under the pin; set by a fresh `Newest` read.
    pub newest_place: Option<u64>,
    /// The oldest place now loaded on the screen.
    pub loaded_oldest_place: Option<u64>,
    pub unsent_newest_first: Vec<ViewedItem>,
    pub source_exhausted: bool,
    /// Item ids the page sent: their retained changes are now on screen.
    pub sent_item_ids: Vec<String>,
    /// A fresh cut replaces the pin and every retained change.
    pub fresh_pin: bool,
}

#[derive(Debug, thiserror::Error, Eq, PartialEq)]
#[error("Read completed after its session copy was closed, evicted or replaced")]
pub struct LateCompletion;

#[derive(Clone, Debug)]
struct RetainedChange {
    sequence: u64,
    place: u64,
    item: RawRouterItem,
}

#[derive(Debug)]
struct PinnedCopy {
    pin_id: String,
    as_of: SessionPosition,
    newest_place: u64,
    loaded_oldest_place: Option<u64>,
    unsent_newest_first: Vec<ViewedItem>,
    source_exhausted: bool,
}

#[derive(Debug)]
struct SessionCopy {
    generation: u64,
    last_used: u64,
    attachments: u32,
    pin: Option<PinnedCopy>,
    unloaded: HashMap<String, RetainedChange>,
    dirty: bool,
    in_flight_bytes: u64,
}

impl SessionCopy {
    fn bytes(&self) -> u64 {
        let unsent: u64 = self.pin.as_ref().map_or(0, |pin| {
            pin.unsent_newest_first
                .iter()
                .map(|item| item.view.byte_len as u64)
                .sum()
        });
        unsent + self.unloaded_bytes() + self.in_flight_bytes
    }

    fn unloaded_bytes(&self) -> u64 {
        self.unloaded
            .values()
            .map(|change| change.item.byte_len() as u64)
            .sum()
    }
}

#[derive(Debug, Default)]
struct CacheState {
    sessions: HashMap<SessionRef, SessionCopy>,
    next_generation: u64,
    clock: u64,
    peak: u64,
    dirty_marked: u64,
}

impl CacheState {
    fn total_bytes(&self) -> u64 {
        self.sessions.values().map(SessionCopy::bytes).sum()
    }

    fn touch(&mut self, target: &SessionRef) -> &mut SessionCopy {
        self.clock += 1;
        let clock = self.clock;
        let next_generation = &mut self.next_generation;
        let copy = self.sessions.entry(target.clone()).or_insert_with(|| {
            *next_generation += 1;
            SessionCopy {
                generation: *next_generation,
                last_used: clock,
                attachments: 0,
                pin: None,
                unloaded: HashMap::new(),
                dirty: false,
                in_flight_bytes: 0,
            }
        });
        copy.last_used = clock;
        copy
    }

    fn live_copy(&mut self, ticket: &CopyTicket) -> Result<&mut SessionCopy, LateCompletion> {
        match self.sessions.get_mut(&ticket.target) {
            Some(copy) if copy.generation == ticket.generation => Ok(copy),
            _ => Err(LateCompletion),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct SessionCopyCache {
    limits: CopyLimits,
    state: Arc<Mutex<CacheState>>,
}

impl SessionCopyCache {
    pub fn new(limits: CopyLimits) -> Self {
        Self {
            limits,
            state: Arc::default(),
        }
    }

    pub fn limits(&self) -> CopyLimits {
        self.limits
    }

    fn lock(&self) -> MutexGuard<'_, CacheState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn counters(&self) -> CopyCounters {
        let state = self.lock();
        CopyCounters {
            copy_bytes_current: state.total_bytes(),
            copy_bytes_peak: state.peak,
            unloaded_changes_current: state
                .sessions
                .values()
                .map(|copy| copy.unloaded.len() as u64)
                .sum(),
            dirty_ranges_marked_total: state.dirty_marked,
            sessions_cached: state.sessions.len() as u64,
        }
    }

    /// Begin a read of `target`, opening its copy when none exists.
    pub fn begin_read(&self, target: &SessionRef) -> CopyTicket {
        let mut state = self.lock();
        let generation = state.touch(target).generation;
        CopyTicket {
            target: target.clone(),
            generation,
        }
    }

    /// The unsent run an `OlderThan` page under `pin_id` before `before` can start from.
    /// A dirty range retires the pin: the reader must take a fresh cut. So does a pin the copy
    /// no longer holds (replaced, evicted, retired) and a `before` that does not continue the
    /// range the screen loaded: the retained changes that page needs may be gone, or the page
    /// would skip or repeat messages.
    pub fn older_run(
        &self,
        ticket: &CopyTicket,
        pin_id: &str,
        before: u64,
    ) -> Result<CopiedRun, StartAgainReason> {
        let mut state = self.lock();
        let Ok(copy) = state.live_copy(ticket) else {
            return Err(StartAgainReason::PinExpired);
        };
        if copy.dirty {
            copy.pin = None;
            copy.unloaded.clear();
            copy.dirty = false;
            return Err(StartAgainReason::RangeDirty);
        }
        match &copy.pin {
            Some(pin) if pin.pin_id == pin_id && pin.loaded_oldest_place == Some(before) => {
                let items: Vec<ViewedItem> = pin
                    .unsent_newest_first
                    .iter()
                    .filter(|item| item.view.order < before)
                    .cloned()
                    .collect();
                let source_before = items.last().map_or(before, |item| item.view.order);
                Ok(CopiedRun {
                    as_of: pin.as_of.clone(),
                    items_newest_first: items,
                    source_before: (!pin.source_exhausted).then_some(source_before),
                    source_exhausted: pin.source_exhausted,
                })
            }
            _ => Err(StartAgainReason::PinExpired),
        }
    }

    /// Merge retained live changes into an item a source page read as of `as_of_event`:
    /// a change saved after the page's pin is newer than the page's body and wins.
    pub fn merge_retained(
        &self,
        ticket: &CopyTicket,
        as_of_event: u64,
        item: ViewedItem,
    ) -> ViewedItem {
        let mut state = self.lock();
        let Ok(copy) = state.live_copy(ticket) else {
            return item;
        };
        match copy.unloaded.get(&item.view.id) {
            Some(change) if change.sequence > as_of_event => {
                ViewedItem::read(change.item.clone()).unwrap_or(item)
            }
            _ => item,
        }
    }

    /// Charge bytes an in-flight assembly holds; released by the returned guard.
    pub fn charge_in_flight(&self, ticket: &CopyTicket, bytes: u64) -> InFlightCharge {
        let mut state = self.lock();
        let charged = match state.live_copy(ticket) {
            Ok(copy) => {
                copy.in_flight_bytes += bytes;
                bytes
            }
            Err(LateCompletion) => 0,
        };
        let total = state.total_bytes();
        state.peak = state.peak.max(total);
        InFlightCharge {
            cache: self.clone(),
            ticket: ticket.clone(),
            bytes: charged,
        }
    }

    fn release_in_flight(&self, ticket: &CopyTicket, bytes: u64) {
        let mut state = self.lock();
        if let Ok(copy) = state.live_copy(ticket) {
            copy.in_flight_bytes = copy.in_flight_bytes.saturating_sub(bytes);
        }
    }

    /// Store what a completed read leaves behind. A read whose generation moved on is
    /// discarded whole and leaves nothing.
    pub fn complete_read(
        &self,
        ticket: &CopyTicket,
        completed: CompletedRead,
    ) -> Result<(), LateCompletion> {
        let mut state = self.lock();
        let copy = state.live_copy(ticket)?;
        if completed.fresh_pin {
            // A change saved after the new cut to an item the new page did not load arrived
            // while the read ran: the cut does not include it, so it stays retained.
            let as_of = completed.as_of.event().0;
            let loaded_oldest = completed.loaded_oldest_place;
            copy.unloaded.retain(|_, change| {
                change.sequence > as_of && loaded_oldest.is_some_and(|oldest| change.place < oldest)
            });
            copy.dirty = false;
            copy.pin = Some(PinnedCopy {
                pin_id: completed.pin_id,
                as_of: completed.as_of,
                newest_place: completed.newest_place.unwrap_or(0),
                loaded_oldest_place: completed.loaded_oldest_place,
                unsent_newest_first: completed.unsent_newest_first,
                source_exhausted: completed.source_exhausted,
            });
        } else if let Some(pin) = copy
            .pin
            .as_mut()
            .filter(|pin| pin.pin_id == completed.pin_id)
        {
            if let Some(oldest) = completed.loaded_oldest_place {
                pin.loaded_oldest_place = Some(
                    pin.loaded_oldest_place
                        .map_or(oldest, |held| held.min(oldest)),
                );
            }
            pin.unsent_newest_first = completed.unsent_newest_first;
            pin.source_exhausted = completed.source_exhausted;
            // Sent under the pin the copy holds: those changes are on that screen now.
            for id in &completed.sent_item_ids {
                copy.unloaded.remove(id);
            }
        }
        // A read under a replaced pin went to a screen that pin no longer serves: the changes
        // kept for the current pin stay.
        let target = ticket.target.clone();
        self.enforce_bounds(&mut state, &target);
        Ok(())
    }

    /// Feed one live item from the session's observation. Changes to items older than the
    /// screen's loaded range are retained, bounded by `A23`; past the bound the range turns
    /// dirty and the retained changes are dropped.
    pub fn apply_live(&self, target: &SessionRef, sequence: u64, item: &RawRouterItem) {
        let Ok(viewed) = ViewedItem::read(item.clone()) else {
            return;
        };
        let mut state = self.lock();
        let Some(copy) = state.sessions.get_mut(target) else {
            return;
        };
        let Some(pin) = copy.pin.as_mut() else {
            return;
        };
        if sequence <= pin.as_of.event().0 || viewed.view.order > pin.newest_place {
            return;
        }
        if pin
            .loaded_oldest_place
            .is_some_and(|oldest| viewed.view.order >= oldest)
        {
            // Loaded on screen: the live stream itself carries this change.
            return;
        }
        // Folded into the overread when the item is there; retained either way, because the
        // session bound may trim the overread copy and the source re-read is as of the pin.
        if let Some(unsent) = pin
            .unsent_newest_first
            .iter_mut()
            .find(|unsent| unsent.view.id == viewed.view.id)
        {
            *unsent = viewed.clone();
        }
        copy.unloaded.insert(
            viewed.view.id.clone(),
            RetainedChange {
                sequence,
                place: viewed.view.order,
                item: viewed.item,
            },
        );
        if copy.unloaded.len() as u64 > self.limits.unloaded_changes
            || copy.unloaded_bytes() > self.limits.unloaded_change_bytes
        {
            copy.unloaded.clear();
            copy.dirty = true;
            state.dirty_marked += 1;
        }
        let target = target.clone();
        self.enforce_bounds(&mut state, &target);
    }

    /// One more open attachment (observation) of `target`.
    pub fn attach(&self, target: &SessionRef) {
        self.lock().touch(target).attachments += 1;
    }

    /// One attachment of `target` closed; the last one drops the session's copy at once.
    pub fn detach(&self, target: &SessionRef) {
        let mut state = self.lock();
        let close = match state.sessions.get_mut(target) {
            Some(copy) => {
                copy.attachments = copy.attachments.saturating_sub(1);
                copy.attachments == 0
            }
            None => false,
        };
        if close {
            state.sessions.remove(target);
        }
    }

    fn enforce_bounds(&self, state: &mut CacheState, target: &SessionRef) {
        if let Some(copy) = state.sessions.get_mut(target) {
            // Per session: drop the oldest unsent items first; the source can re-read them.
            while copy.bytes() > self.limits.session_bytes {
                let Some(pin) = copy.pin.as_mut() else { break };
                if pin.unsent_newest_first.pop().is_none() {
                    break;
                }
                pin.source_exhausted = false;
            }
            if copy.bytes() > self.limits.session_bytes {
                copy.unloaded.clear();
                copy.dirty = true;
                state.dirty_marked += 1;
            }
        }
        // Across sessions: evict whole least-recently-used copies other than this one.
        while state.total_bytes() > self.limits.global_bytes {
            let victim = state
                .sessions
                .iter()
                .filter(|(key, _)| *key != target)
                .min_by_key(|(_, copy)| copy.last_used)
                .map(|(key, _)| key.clone());
            match victim {
                Some(key) => {
                    state.sessions.remove(&key);
                }
                None => break,
            }
        }
        let total = state.total_bytes();
        state.peak = state.peak.max(total);
    }
}

/// Bytes an in-flight assembly holds, released when the read finishes or is dropped.
pub struct InFlightCharge {
    cache: SessionCopyCache,
    ticket: CopyTicket,
    bytes: u64,
}

impl Drop for InFlightCharge {
    fn drop(&mut self) {
        if self.bytes > 0 {
            self.cache.release_in_flight(&self.ticket, self.bytes);
        }
    }
}

#[cfg(test)]
#[path = "copy_cache_test.rs"]
mod tests;

#[cfg(test)]
#[path = "copy_cache_model_test.rs"]
mod model_tests;
