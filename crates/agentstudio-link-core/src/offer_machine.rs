//! The daemon's offer machine (M8): the one place the daemon chooses what to
//! send (R7, R9, R10, R13).
//!
//! Each turn it handles stopped streams first (their Router reads are
//! cancelled and nothing more of them is offered), then offers control, then
//! the session on the screen, whose live text and ready page take turns (the
//! page gets the next usable turn after at most A29's live offers), then
//! everything else in turn. A page is offered in pieces of at most 16 KiB and
//! never more than one piece of history a turn. A rank that is blocked is
//! skipped, not waited on. It counts no connection allowance (R19, D4): the
//! fixed windows keep the room for control and live text (A21). A command
//! stream's reply goes at rank 1 with control (M4, R49), and at most
//! `UPWARD_STREAM_SLOTS` command streams are open at once: one more is refused
//! and counted with no state change.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use agentstudio_link_wire::wire_limits::{
    LIVE_OFFERS_BEFORE_PAGE_TURN, OFFER_PIECE_BYTES, UPWARD_STREAM_SLOTS,
};
use agentstudio_link_wire::{OfferClass, ScreenFocus, SessionRef, StreamKind, StreamRefusal};

/// Which kind of data a lane carries on the daemon side.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaneKind {
    MachinePage,
    Control,
    /// One command call's reply (M4): rank 1, whatever the screen shows.
    Command,
    Live {
        session: SessionRef,
    },
    Page {
        session: SessionRef,
    },
}

#[derive(Clone, Debug)]
struct Lane {
    kind: LaneKind,
    /// Whole messages (control, live) or page bytes in arrival order.
    pending: VecDeque<Vec<u8>>,
    pending_bytes: usize,
    /// The front entry is the rest of a frame already partly on the wire;
    /// it must be sent before anything else, even when the lane is cut.
    front_partial: bool,
    /// The rank the lane opened with, kept only by the wrong build that
    /// ranks each stream once (V9 case 7).
    ranked_at_open: Option<OfferClass>,
}

/// One write the daemon makes this turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfferWrite {
    pub stream_id: u64,
    pub class: OfferClass,
    pub bytes: Vec<u8>,
    /// True when this write is a piece of history (a page).
    pub history: bool,
}

/// Everything one turn decided, in order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnPlan {
    /// Stopped streams handled first: cancel their Router reads.
    pub cancelled_reads: Vec<u64>,
    pub writes: Vec<OfferWrite>,
}

#[derive(Clone, Debug, Default)]
pub struct OfferMachine {
    applied: Option<ScreenFocus>,
    lanes: BTreeMap<u64, Lane>,
    stopped: BTreeSet<u64>,
    live_streak: u32,
    background_after: Option<u64>,
    refused_commands: u64,
    /// The wrong build: a lane keeps the rank it opened with.
    ranks_frozen_at_open: bool,
}

impl OfferMachine {
    pub fn new() -> Self {
        Self::default()
    }

    /// A deliberate wrong build for V9's negative control: each lane is
    /// ranked once, by the switch applied when it opens, and a later switch
    /// never re-ranks it. Only `agentstudio-link-quiche`'s
    /// `rank_streams_once_at_open` control, which a product build cannot turn
    /// on, builds one.
    pub fn ranking_once_at_open() -> Self {
        Self {
            ranks_frozen_at_open: true,
            ..Self::default()
        }
    }

    /// The switch the daemon applies: the highest switch number seen.
    pub fn applied(&self) -> Option<&ScreenFocus> {
        self.applied.as_ref()
    }

    pub fn refused_commands(&self) -> u64 {
        self.refused_commands
    }

    pub fn live_streak(&self) -> u32 {
        self.live_streak
    }

    /// Bytes the offer machine holds for the connection (daemon link memory).
    pub fn tracked_bytes(&self) -> usize {
        self.lanes.values().map(|lane| lane.pending_bytes).sum()
    }

    pub fn has_lane(&self, stream_id: u64) -> bool {
        self.lanes.contains_key(&stream_id)
    }

    /// Bytes still waiting on a lane, or `None` for no such lane.
    pub fn pending_bytes(&self, stream_id: u64) -> Option<usize> {
        self.lanes.get(&stream_id).map(|lane| lane.pending_bytes)
    }

    /// True while the lane holds the rest of a frame already partly
    /// written: the stream is not on a frame boundary.
    pub fn has_partial_frame(&self, stream_id: u64) -> bool {
        self.lanes
            .get(&stream_id)
            .is_some_and(|lane| lane.front_partial && !lane.pending.is_empty())
    }

    /// Drops everything waiting on a lane (a follow cut off for falling
    /// behind, R14) and returns how many bytes were let go. The rest of a
    /// frame already partly written is kept, so the stream stays on a frame
    /// boundary.
    pub fn discard_pending(&mut self, stream_id: u64) -> usize {
        match self.lanes.get_mut(&stream_id) {
            Some(lane) => {
                let kept = if lane.front_partial {
                    lane.pending.pop_front()
                } else {
                    None
                };
                lane.pending.clear();
                let kept_bytes = kept.as_ref().map_or(0, Vec::len);
                if let Some(kept) = kept {
                    lane.pending.push_back(kept);
                }
                let dropped = lane.pending_bytes - kept_bytes;
                lane.pending_bytes = kept_bytes;
                dropped
            }
            None => 0,
        }
    }

    /// Applies a switch from a switch message or from any request naming the
    /// screen; a lower or equal number arriving late is ignored.
    pub fn apply_focus(&mut self, focus: &ScreenFocus) -> bool {
        let newer = self
            .applied
            .as_ref()
            .is_none_or(|applied| focus.switch_number > applied.switch_number);
        if newer {
            self.applied = Some(focus.clone());
        }
        newer
    }

    /// Command lanes open now.
    pub fn command_lanes(&self) -> usize {
        self.lanes
            .values()
            .filter(|lane| lane.kind == LaneKind::Command)
            .count()
    }

    /// A stream the gateway opened. A command stream past the upward slots
    /// is refused and changes nothing but the refusal count.
    pub fn open_lane(
        &mut self,
        stream_id: u64,
        kind: StreamKind,
        session: Option<SessionRef>,
    ) -> Result<(), StreamRefusal> {
        let lane_kind = match (kind, session) {
            (StreamKind::Command, _) if self.command_lanes() >= UPWARD_STREAM_SLOTS => {
                self.refused_commands += 1;
                return Err(StreamRefusal::CommandStreamsFull);
            }
            (StreamKind::Command, _) => LaneKind::Command,
            (StreamKind::Control, _) => LaneKind::Control,
            (StreamKind::LiveFollow, Some(session)) => LaneKind::Live { session },
            (StreamKind::Page, Some(session)) => LaneKind::Page { session },
            (StreamKind::Page, None) => LaneKind::MachinePage,
            (StreamKind::LiveFollow, None) => {
                return Err(StreamRefusal::UnknownApplication);
            }
        };
        let ranked_at_open = self
            .ranks_frozen_at_open
            .then(|| self.class_of_kind(&lane_kind));
        self.lanes.insert(
            stream_id,
            Lane {
                kind: lane_kind,
                pending: VecDeque::new(),
                pending_bytes: 0,
                front_partial: false,
                ranked_at_open,
            },
        );
        Ok(())
    }

    /// Queues bytes ready to offer on a lane (whole messages for control and
    /// live; page bytes, cut into pieces at offer time).
    pub fn enqueue(&mut self, stream_id: u64, bytes: Vec<u8>) -> bool {
        if self.stopped.contains(&stream_id) {
            return false;
        }
        match self.lanes.get_mut(&stream_id) {
            Some(lane) => {
                lane.pending_bytes += bytes.len();
                lane.pending.push_back(bytes);
                true
            }
            None => false,
        }
    }

    /// Puts back the part of a write the transport did not take, in front.
    pub fn requeue_front(&mut self, stream_id: u64, bytes: Vec<u8>) {
        if self.stopped.contains(&stream_id) || bytes.is_empty() {
            return;
        }
        if let Some(lane) = self.lanes.get_mut(&stream_id) {
            lane.pending_bytes += bytes.len();
            lane.pending.push_front(bytes);
            lane.front_partial = true;
        }
    }

    /// The gateway stopped this stream; handled first next turn.
    pub fn stop(&mut self, stream_id: u64) {
        if self.lanes.contains_key(&stream_id) {
            self.stopped.insert(stream_id);
        }
    }

    /// The stream finished on the daemon side; nothing more is offered.
    pub fn close_lane(&mut self, stream_id: u64) {
        self.lanes.remove(&stream_id);
    }

    fn class_of(&self, lane: &Lane) -> OfferClass {
        lane.ranked_at_open
            .unwrap_or_else(|| self.class_of_kind(&lane.kind))
    }

    /// The rank of a lane of `kind` under the switch applied now.
    fn class_of_kind(&self, kind: &LaneKind) -> OfferClass {
        let on_screen = |session: &SessionRef| {
            self.applied
                .as_ref()
                .is_some_and(|applied| &applied.session == session)
        };
        match kind {
            LaneKind::Control | LaneKind::Command => OfferClass::Control,
            LaneKind::Live { session } | LaneKind::Page { session } if on_screen(session) => {
                OfferClass::OnScreen
            }
            LaneKind::MachinePage | LaneKind::Live { .. } | LaneKind::Page { .. } => {
                OfferClass::Background
            }
        }
    }

    fn take_offer(&mut self, stream_id: u64, class: OfferClass) -> Option<OfferWrite> {
        let lane = self.lanes.get_mut(&stream_id)?;
        let history = matches!(lane.kind, LaneKind::MachinePage | LaneKind::Page { .. });
        let mut bytes = lane.pending.pop_front()?;
        lane.front_partial = false;
        if history && bytes.len() > OFFER_PIECE_BYTES {
            let rest = bytes.split_off(OFFER_PIECE_BYTES);
            lane.pending.push_front(rest);
            lane.front_partial = true;
        }
        lane.pending_bytes -= bytes.len();
        Some(OfferWrite {
            stream_id,
            class,
            bytes,
            history,
        })
    }

    fn ready(&self, writable: &impl Fn(u64) -> bool) -> Vec<(u64, OfferClass, bool)> {
        self.lanes
            .iter()
            .filter(|(stream_id, lane)| !lane.pending.is_empty() && writable(**stream_id))
            .map(|(stream_id, lane)| {
                (
                    *stream_id,
                    self.class_of(lane),
                    matches!(lane.kind, LaneKind::MachinePage | LaneKind::Page { .. }),
                )
            })
            .collect()
    }

    /// One turn. `writable` says whether a stream can take bytes now; a
    /// blocked lane is skipped, not waited on.
    pub fn turn(&mut self, writable: impl Fn(u64) -> bool) -> TurnPlan {
        let mut plan = TurnPlan::default();
        // 1. Stopped streams: nothing more of them is offered.
        for stream_id in std::mem::take(&mut self.stopped) {
            self.lanes.remove(&stream_id);
            plan.cancelled_reads.push(stream_id);
        }
        let ready = self.ready(&writable);
        // 2. Rank 1: every ready control message.
        for (stream_id, _, _) in ready
            .iter()
            .filter(|(_, class, _)| *class == OfferClass::Control)
        {
            while let Some(write) = self.take_offer(*stream_id, OfferClass::Control) {
                plan.writes.push(write);
            }
        }
        // 3. The session on the screen: live text and its page take turns.
        let on_screen_live = ready
            .iter()
            .find(|(_, class, history)| *class == OfferClass::OnScreen && !history)
            .map(|(stream_id, _, _)| *stream_id);
        let on_screen_page = ready
            .iter()
            .find(|(_, class, history)| *class == OfferClass::OnScreen && *history)
            .map(|(stream_id, _, _)| *stream_id);
        let screen_choice = match (on_screen_live, on_screen_page) {
            (Some(_), Some(page)) if self.live_streak >= LIVE_OFFERS_BEFORE_PAGE_TURN => {
                Some((page, true))
            }
            (Some(live), _) => Some((live, false)),
            (None, Some(page)) => Some((page, true)),
            (None, None) => None,
        };
        if let Some((stream_id, is_page)) = screen_choice {
            if is_page {
                self.live_streak = 0;
            } else if on_screen_page.is_some() {
                self.live_streak += 1;
            } else {
                self.live_streak = 0;
            }
            if let Some(write) = self.take_offer(stream_id, OfferClass::OnScreen) {
                plan.writes.push(write);
            }
            return plan;
        }
        self.live_streak = 0;
        // 4. Everything else, in turn: one offer.
        let background: Vec<u64> = ready
            .iter()
            .filter(|(_, class, _)| *class == OfferClass::Background)
            .map(|(stream_id, _, _)| *stream_id)
            .collect();
        let next = background
            .iter()
            .find(|stream_id| {
                self.background_after
                    .is_none_or(|after| **stream_id > after)
            })
            .or_else(|| background.first())
            .copied();
        if let Some(stream_id) = next {
            self.background_after = Some(stream_id);
            if let Some(write) = self.take_offer(stream_id, OfferClass::Background) {
                plan.writes.push(write);
            }
        }
        plan
    }
}

#[cfg(test)]
#[path = "offer_machine_test.rs"]
mod offer_machine_test;
