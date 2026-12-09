//! The page machine (M7): set room aside, read whole, show once, let go.
//!
//! It owns every page, search and inspect request from asked to ended
//! (R8, R9, R11, R16, R18, R30). A request reads only when a reading place,
//! a place for a cancelled stream and a stream number are all free (a read
//! holds its place for a cancelled stream while it reads); room for
//! a whole frame is set aside before reading; the answer is handed on only
//! whole and checked, at most once; a cancel frees the room at once while
//! the stopped stream is counted until it is gone. A lost connection ends
//! the attempt, not the request, which is read again within its own
//! deadline across attempts. An ended request leaves the open table for a
//! fixed list of the most recent endings, so the table's memory is bounded
//! however long the link lives (R14).

use std::collections::{BTreeMap, VecDeque};

use agentstudio_link_wire::limits::{
    PAGE_ABANDONING_SLOTS, PAGE_DEADLINE, PAGE_NO_PROGRESS_LIMIT, PAGE_READING_SLOTS, RELEASE_TIME,
};
use agentstudio_link_wire::{
    CheckedPage, ConnectionNumber, FramingError, PageEnd, PageFailureReason, RequestId,
};

use crate::clock::LinkInstant;
use crate::ended_ids::{ForgottenAs, ForgottenRequestIds};

/// Room set aside per page being read or handed over: one whole link body,
/// which the page reader never lets a page pass.
pub const PAGE_ROOM_BYTES: usize = agentstudio_link_wire::limits::PAGE_ROOM_BYTES;
/// The most room pages may hold at once.
pub const PAGE_ROOM_LIMIT_BYTES: usize = PAGE_READING_SLOTS * PAGE_ROOM_BYTES;

/// What a page-kind call is; all count in the same limits (R30).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageKind {
    History,
    Search,
    Inspect,
}

/// One stream on one connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StreamRef {
    pub connection: ConnectionNumber,
    pub stream_id: u64,
}

/// How a request ended, from the screen's side.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageOutcome {
    /// The whole, checked page was handed on.
    Shown,
    /// Any other named ending (cancelled, refused, expired, failed).
    Ended(PageEnd),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageState {
    /// Waiting for a reading place, room and a stream number.
    Asked,
    /// One stream with room set aside.
    Reading {
        stream: StreamRef,
        last_progress: LinkInstant,
        bytes_read: usize,
    },
    /// The whole, checked page, waiting for its turn to be handed on. It
    /// belongs to the connection it was read on and is let go if that
    /// connection is lost first (R33).
    HandingOver {
        page: CheckedPage,
        connection: ConnectionNumber,
    },
    Ended(PageOutcome),
}

/// What the gateway does after one step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageEffect {
    /// Hand this whole page on to the shim. Emitted at most once a request.
    Publish {
        request: RequestId,
        page: CheckedPage,
    },
    /// Shut this stream for reading now (frees our buffers at once).
    ShutdownRead(StreamRef),
    /// The request ended with this named ending; nothing of it is shown.
    Ended { request: RequestId, end: PageEnd },
    /// Six stopped streams are still not gone after the release time.
    ConnectionStuck,
    /// The step applied with nothing for the gateway to do.
    Accepted,
    /// The step names an unknown request or stream, or an old connection,
    /// or replays a request already ended; nothing changed and the refusal
    /// is counted. Nothing is owed the screen.
    Refused,
    /// An ask not taken, for a reason the screen is told (R17): nothing was
    /// opened, nothing is asked of the daemon, and no ending follows.
    AskRefused {
        request: RequestId,
        reason: PageAskRefusal,
    },
}

/// Why an ask was not taken, as the screen is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageAskRefusal {
    /// The gateway already holds its most asks in flight; ask again later.
    AsksInFlight,
    /// The number is at or below the floor the forgotten request numbers
    /// folded into: it may replay a request already ended, which must not
    /// be shown twice (V5). Ask again with a new number.
    BelowReplayFloor,
}

/// How an ask for a number is answered, decided before anything is opened
/// and before the gateway counts its asks in flight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AskClass {
    /// Not open, not known to have ended, above the forgotten floor: the ask
    /// opens a request.
    Fresh,
    /// Open now or known to have ended: a replay, refused silently (V5).
    Replay,
    /// At or below the forgotten floor: refused with `BelowReplayFloor`.
    AtOrBelowFloor,
}

#[derive(Clone, Debug)]
struct RequestEntry {
    kind: PageKind,
    deadline: LinkInstant,
    state: PageState,
}

/// Why a read could not start now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartRefusal {
    NotAsked,
    NoReadingPlace,
    NoAbandoningPlace,
    NoStreamNumber,
}

/// Ended requests remembered in full, oldest first. The oldest is forgotten
/// past this, but its number is kept among the forgotten numbers, so a
/// replay of it is still refused (V5: a page is shown at most once per
/// request) while a number never asked is still taken.
pub const REMEMBERED_ENDED_REQUESTS: usize = 1024;
/// Tracked memory per open request: its entry, twice over for the map's
/// nodes, which may be half empty.
pub const OPEN_REQUEST_RECORD_BYTES: usize =
    2 * (std::mem::size_of::<RequestId>() + std::mem::size_of::<RequestEntry>());
/// Tracked memory per remembered ended request.
pub const ENDED_REQUEST_RECORD_BYTES: usize = std::mem::size_of::<(RequestId, PageState)>();
/// Tracked memory per stopped stream counted until it is gone.
pub const ABANDONED_STREAM_RECORD_BYTES: usize =
    2 * (std::mem::size_of::<StreamRef>() + std::mem::size_of::<LinkInstant>());

#[derive(Clone, Debug, Default)]
pub struct PageTable {
    /// Requests not yet ended.
    requests: BTreeMap<RequestId, RequestEntry>,
    /// The most recent endings, oldest first, at most
    /// `REMEMBERED_ENDED_REQUESTS`; each state is `Ended`.
    ended: VecDeque<(RequestId, PageState)>,
    /// The numbers of endings forgotten from `ended`, as coalesced ranges.
    forgotten: ForgottenRequestIds,
    abandoning: BTreeMap<StreamRef, LinkInstant>,
    refused_events: u64,
}

impl PageTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// An open request's state, or a remembered ended one's.
    pub fn state(&self, request: RequestId) -> Option<&PageState> {
        match self.requests.get(&request) {
            Some(entry) => Some(&entry.state),
            None => self
                .ended
                .iter()
                .find(|(ended, _)| *ended == request)
                .map(|(_, state)| state),
        }
    }

    pub fn refused_events(&self) -> u64 {
        self.refused_events
    }

    /// How many times a request was handed on: once if it ended shown, as
    /// a page is handed on only by the step that ends it shown.
    pub fn publications(&self, request: RequestId) -> u32 {
        u32::from(matches!(
            self.state(request),
            Some(PageState::Ended(PageOutcome::Shown))
        ))
    }

    /// Requests the table holds: open ones and remembered endings.
    pub fn remembered_requests(&self) -> usize {
        self.requests.len() + self.ended.len()
    }

    /// The table's own tracked memory: open entries, the list of endings
    /// and the stopped streams still counted.
    pub fn tracked_bytes(&self) -> usize {
        self.requests.len() * OPEN_REQUEST_RECORD_BYTES
            + self.ended.capacity() * ENDED_REQUEST_RECORD_BYTES
            + self.abandoning.len() * ABANDONED_STREAM_RECORD_BYTES
            + self.forgotten.tracked_bytes()
    }

    /// The forgotten ended request numbers.
    pub fn forgotten_requests(&self) -> &ForgottenRequestIds {
        &self.forgotten
    }

    pub fn reading_count(&self) -> usize {
        self.requests
            .values()
            .filter(|entry| matches!(entry.state, PageState::Reading { .. }))
            .count()
    }

    pub fn abandoning_count(&self) -> usize {
        self.abandoning.len()
    }

    pub fn is_abandoning(&self, stream: StreamRef) -> bool {
        self.abandoning.contains_key(&stream)
    }

    /// Room set aside now: a whole body per page being read or handed over.
    /// Abandoned streams hold none; their room was freed at the cancel.
    pub fn room_held_bytes(&self) -> usize {
        self.requests
            .values()
            .filter(|entry| {
                matches!(
                    entry.state,
                    PageState::Reading { .. } | PageState::HandingOver { .. }
                )
            })
            .count()
            * PAGE_ROOM_BYTES
    }

    /// The room a whole, checked page waiting to be handed on takes, if this
    /// request has one: each item's bytes and its slot in the item list,
    /// charged as the page reader charged them.
    pub fn checked_page_bytes(&self, request: RequestId) -> Option<usize> {
        match self.state(request) {
            Some(PageState::HandingOver { page, .. }) => Some(page.storage_bytes()),
            _ => None,
        }
    }

    /// The bytes of every whole, checked page waiting to be handed on: they
    /// stay inside each request's room until the screen can take them.
    pub fn handing_over_bytes(&self) -> usize {
        self.requests
            .keys()
            .filter_map(|request| self.checked_page_bytes(*request))
            .sum()
    }

    /// Requests still open (not ended).
    pub fn open_requests(&self) -> impl Iterator<Item = RequestId> + '_ {
        self.requests.keys().copied()
    }

    /// The oldest asked request, if a read could start for it now given
    /// `stream_numbers_free` from the transport.
    pub fn next_startable(&self, stream_numbers_free: u64) -> Option<RequestId> {
        self.check_capacity(stream_numbers_free).ok()?;
        self.requests
            .iter()
            .find(|(_, entry)| entry.state == PageState::Asked)
            .map(|(request, _)| *request)
    }

    fn check_capacity(&self, stream_numbers_free: u64) -> Result<(), StartRefusal> {
        if self.room_held_bytes() + PAGE_ROOM_BYTES > PAGE_ROOM_LIMIT_BYTES {
            return Err(StartRefusal::NoReadingPlace);
        }
        // Every read keeps a place to be abandoned in, so a cancel or a
        // deadline never takes the abandoned streams past their limit.
        if self.abandoning.len() + self.reading_count() >= PAGE_ABANDONING_SLOTS {
            return Err(StartRefusal::NoAbandoningPlace);
        }
        if stream_numbers_free == 0 {
            return Err(StartRefusal::NoStreamNumber);
        }
        Ok(())
    }

    fn refuse(&mut self) -> Vec<PageEffect> {
        self.refused_events += 1;
        vec![PageEffect::Refused]
    }

    fn end(&mut self, request: RequestId, end: PageEnd) -> PageEffect {
        self.retire(request, PageOutcome::Ended(end.clone()));
        PageEffect::Ended { request, end }
    }

    /// Moves an open request to the remembered endings, forgetting the
    /// oldest ending past the limit but keeping its number.
    fn retire(&mut self, request: RequestId, outcome: PageOutcome) {
        if self.requests.remove(&request).is_none() {
            return;
        }
        if self.ended.len() >= REMEMBERED_ENDED_REQUESTS
            && let Some((forgotten, _)) = self.ended.pop_front()
        {
            self.forgotten.insert(forgotten);
        }
        self.ended.push_back((request, PageState::Ended(outcome)));
    }

    /// The number belongs to a request that already ended, remembered in
    /// full or forgotten exactly.
    fn has_ended(&self, request: RequestId) -> bool {
        self.forgotten.lookup(request) == Some(ForgottenAs::Ended)
            || self.ended.iter().any(|(ended, _)| *ended == request)
    }

    fn abandon(&mut self, stream: StreamRef, now: LinkInstant) -> PageEffect {
        self.abandoning.insert(stream, now);
        PageEffect::ShutdownRead(stream)
    }

    /// How an ask for this number would be answered, without asking.
    pub fn classify_ask(&self, request: RequestId) -> AskClass {
        if self.requests.contains_key(&request) || self.has_ended(request) {
            return AskClass::Replay;
        }
        // An exact ending, kept in full or in a range, wins over the floor.
        match self.forgotten.lookup(request) {
            Some(ForgottenAs::AtOrBelowFloor) => AskClass::AtOrBelowFloor,
            Some(ForgottenAs::Ended) => AskClass::Replay,
            None => AskClass::Fresh,
        }
    }

    /// The screen asks. A newer search cancels every older open search. A
    /// number open or known to have ended is a duplicate and is refused
    /// silently; a number at or below the forgotten floor, which may be new,
    /// is refused with a reason the screen is told.
    pub fn ask(&mut self, request: RequestId, kind: PageKind, now: LinkInstant) -> Vec<PageEffect> {
        match self.classify_ask(request) {
            AskClass::Replay => return self.refuse(),
            AskClass::AtOrBelowFloor => {
                self.refused_events += 1;
                return vec![PageEffect::AskRefused {
                    request,
                    reason: PageAskRefusal::BelowReplayFloor,
                }];
            }
            AskClass::Fresh => {}
        }
        let mut effects = Vec::new();
        if kind == PageKind::Search {
            let older: Vec<RequestId> = self
                .requests
                .iter()
                .filter(|(_, entry)| entry.kind == PageKind::Search)
                .map(|(older, _)| *older)
                .collect();
            for older in older {
                effects.extend(self.cancel(older, now));
            }
        }
        self.requests.insert(
            request,
            RequestEntry {
                kind,
                deadline: now.after(PAGE_DEADLINE),
                state: PageState::Asked,
            },
        );
        effects.push(PageEffect::Accepted);
        effects
    }

    /// A stream was opened for an asked request: set room aside and read.
    pub fn start_reading(
        &mut self,
        request: RequestId,
        stream: StreamRef,
        stream_numbers_free: u64,
        now: LinkInstant,
    ) -> Result<(), StartRefusal> {
        match self.requests.get(&request) {
            Some(entry) if entry.state == PageState::Asked => {}
            _ => return Err(StartRefusal::NotAsked),
        }
        self.check_capacity(stream_numbers_free)?;
        if let Some(entry) = self.requests.get_mut(&request) {
            entry.state = PageState::Reading {
                stream,
                last_progress: now,
                bytes_read: 0,
            };
        }
        Ok(())
    }

    fn reading_request(&self, stream: StreamRef) -> Option<RequestId> {
        self.requests
            .iter()
            .find_map(|(request, entry)| match entry.state {
                PageState::Reading {
                    stream: reading, ..
                } if reading == stream => Some(*request),
                _ => None,
            })
    }

    /// Bytes arrived on a page stream. Nothing is handed on until the stream
    /// finishes whole.
    pub fn part_arrived(
        &mut self,
        stream: StreamRef,
        bytes: usize,
        now: LinkInstant,
    ) -> Vec<PageEffect> {
        let Some(request) = self.reading_request(stream) else {
            return self.refuse();
        };
        if let Some(entry) = self.requests.get_mut(&request)
            && let PageState::Reading {
                last_progress,
                bytes_read,
                ..
            } = &mut entry.state
        {
            *last_progress = now;
            *bytes_read += bytes;
        }
        vec![PageEffect::Accepted]
    }

    /// A page stream finished cleanly (checked) or failed its framing check.
    /// An answer that completes at or after the request's deadline is
    /// expired, never shown, even before the next tick runs (R18).
    pub fn stream_finished(
        &mut self,
        stream: StreamRef,
        checked: Result<CheckedPage, FramingError>,
        now: LinkInstant,
    ) -> Vec<PageEffect> {
        let Some(request) = self.reading_request(stream) else {
            return self.refuse();
        };
        let past_deadline = self
            .requests
            .get(&request)
            .is_some_and(|entry| now.has_reached(entry.deadline));
        if past_deadline {
            return vec![self.end(
                request,
                PageEnd::Failed {
                    reason: PageFailureReason::DeadlinePassed,
                },
            )];
        }
        match checked {
            Ok(page) if matches!(page.end, PageEnd::Whole { .. }) => {
                if let Some(entry) = self.requests.get_mut(&request) {
                    entry.state = PageState::HandingOver {
                        page,
                        connection: stream.connection,
                    };
                }
                vec![PageEffect::Accepted]
            }
            Ok(page) => vec![self.end(request, page.end)],
            Err(_) => vec![self.end(
                request,
                PageEnd::Failed {
                    reason: PageFailureReason::BadFrame,
                },
            )],
        }
    }

    /// The page's turn to go to the screen: hand it on whole, exactly once.
    /// A page whose turn comes at or after its deadline ends expired and is
    /// never shown, however long it waited checked (R18).
    pub fn hand_over(&mut self, request: RequestId, now: LinkInstant) -> Vec<PageEffect> {
        let Some(entry) = self.requests.get_mut(&request) else {
            return self.refuse();
        };
        let PageState::HandingOver { page, .. } = &entry.state else {
            return self.refuse();
        };
        if now.has_reached(entry.deadline) {
            return vec![self.end(
                request,
                PageEnd::Failed {
                    reason: PageFailureReason::DeadlinePassed,
                },
            )];
        }
        let page = page.clone();
        self.retire(request, PageOutcome::Shown);
        vec![PageEffect::Publish { request, page }]
    }

    /// The screen cancels. Asked and handing-over requests end with nothing
    /// shown; a reading request's stream is shut for reading and its room is
    /// freed now, while the stream is counted until it is gone. A cancel
    /// after the request ended, remembered or forgotten, has no effect.
    pub fn cancel(&mut self, request: RequestId, now: LinkInstant) -> Vec<PageEffect> {
        let Some(entry) = self.requests.get(&request) else {
            if self.has_ended(request) {
                return vec![PageEffect::Accepted];
            }
            return self.refuse();
        };
        match entry.state.clone() {
            PageState::Asked | PageState::HandingOver { .. } => {
                vec![self.end(request, PageEnd::Cancelled)]
            }
            PageState::Reading { stream, .. } => {
                let shutdown = self.abandon(stream, now);
                vec![shutdown, self.end(request, PageEnd::Cancelled)]
            }
            PageState::Ended(_) => vec![PageEffect::Accepted],
        }
    }

    /// A stopped stream is finally gone.
    pub fn stream_gone(&mut self, stream: StreamRef) -> Vec<PageEffect> {
        if self.abandoning.remove(&stream).is_some() {
            vec![PageEffect::Accepted]
        } else {
            self.refuse()
        }
    }

    /// The connection is lost: its attempts end, their requests are asked
    /// again on the next connection, and its stopped streams go with it. A
    /// checked page it delivered that was still waiting to be handed on is
    /// let go with its room: nothing of an old connection is shown (R33).
    pub fn link_lost(&mut self, connection: ConnectionNumber) -> Vec<PageEffect> {
        for entry in self.requests.values_mut() {
            let attempt_connection = match &entry.state {
                PageState::Reading { stream, .. } => Some(stream.connection),
                PageState::HandingOver { connection, .. } => Some(*connection),
                PageState::Asked | PageState::Ended(_) => None,
            };
            if attempt_connection == Some(connection) {
                entry.state = PageState::Asked;
            }
        }
        self.abandoning
            .retain(|stream, _| stream.connection != connection);
        vec![PageEffect::Accepted]
    }

    /// Advances the clock: deadlines, no progress, and stuck stopped streams.
    pub fn on_tick(&mut self, now: LinkInstant) -> Vec<PageEffect> {
        let mut effects = Vec::new();
        let expired: Vec<(RequestId, PageFailureReason)> = self
            .requests
            .iter()
            .filter_map(|(request, entry)| match entry.state {
                PageState::Ended(_) => None,
                _ if now.has_reached(entry.deadline) => {
                    Some((*request, PageFailureReason::DeadlinePassed))
                }
                PageState::Reading { last_progress, .. }
                    if now.has_reached(last_progress.after(PAGE_NO_PROGRESS_LIMIT)) =>
                {
                    Some((*request, PageFailureReason::NoProgress))
                }
                _ => None,
            })
            .collect();
        for (request, reason) in expired {
            if let Some(PageState::Reading { stream, .. }) = self.state(request).cloned() {
                effects.push(self.abandon(stream, now));
            }
            effects.push(self.end(request, PageEnd::Failed { reason }));
        }
        let stuck = self.abandoning.len() >= PAGE_ABANDONING_SLOTS
            && self
                .abandoning
                .values()
                .all(|since| now.has_reached(since.after(RELEASE_TIME)));
        if stuck {
            effects.push(PageEffect::ConnectionStuck);
        }
        effects
    }

    /// The earliest clock-driven step, if any.
    pub fn next_deadline(&self) -> Option<LinkInstant> {
        let request_deadlines = self.requests.values().map(|entry| entry.deadline);
        let release = self
            .abandoning
            .values()
            .map(|since| since.after(RELEASE_TIME));
        request_deadlines.chain(release).min()
    }
}

#[cfg(test)]
#[path = "page_test.rs"]
mod page_test;
