//! The request numbers of ended requests the page machine no longer keeps
//! in full, so a replay of one is still refused (V5: a page is shown at most
//! once per request) while a number never asked stays free to use.
//!
//! Numbers are kept as disjoint closed ranges, merged as soon as they touch,
//! so requests ended in sequence take one range however many there are. The
//! ranges are capped: past `MAX_FORGOTTEN_ID_RANGES` the lowest range folds
//! into a floor, at or below which a number can no longer be told apart
//! from a replay. The page machine refuses such an ask with a named reason
//! the screen sees (R17), never silently. Only a long run of scattered,
//! non-adjacent endings reaches the cap.

use std::collections::BTreeMap;

use agentstudio_link_wire::RequestId;

/// The most disjoint ranges kept before the lowest folds into the floor:
/// 8 KiB at most, what the gateway's 3 MiB (A6) has left beside everything
/// else it keeps (its compile-time budget check holds this).
pub const MAX_FORGOTTEN_ID_RANGES: usize = 256;
/// Tracked memory per range: its map entry, twice over for the map's nodes,
/// which may be half empty.
pub const FORGOTTEN_ID_RANGE_RECORD_BYTES: usize = 2 * (2 * std::mem::size_of::<u64>());
/// Tracked memory at the cap: every range plus the floor.
pub const FORGOTTEN_ID_RANGES_MAX_BYTES: usize = MAX_FORGOTTEN_ID_RANGES
    * FORGOTTEN_ID_RANGE_RECORD_BYTES
    + std::mem::size_of::<Option<RequestId>>();

/// How a request number is known to the forgotten set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForgottenAs {
    /// Inside a kept range: this exact number ended, so an ask for it is a
    /// replay.
    Ended,
    /// At or below the floor the cap folded ranges into: it may have ended
    /// or may never have been asked; the set can no longer tell.
    AtOrBelowFloor,
}

#[derive(Clone, Debug, Default)]
pub struct ForgottenRequestIds {
    /// Closed ranges, first number to last, disjoint and never adjacent.
    ranges: BTreeMap<u64, u64>,
    /// Every number at or below it counts as ended (only once the cap was
    /// reached).
    floor: Option<u64>,
}

impl ForgottenRequestIds {
    pub fn new() -> Self {
        Self::default()
    }

    /// How the set knows this number, if at all. A kept range wins: the
    /// floor only covers numbers whose ranges were folded away.
    pub fn lookup(&self, request: RequestId) -> Option<ForgottenAs> {
        let id = request.0;
        let in_range = self
            .ranges
            .range(..=id)
            .next_back()
            .is_some_and(|(_, last)| id <= *last);
        if in_range {
            Some(ForgottenAs::Ended)
        } else if self.floor.is_some_and(|floor| id <= floor) {
            Some(ForgottenAs::AtOrBelowFloor)
        } else {
            None
        }
    }

    /// True if this number counts as a forgotten ended request, exactly or
    /// at or below the floor.
    pub fn contains(&self, request: RequestId) -> bool {
        self.lookup(request).is_some()
    }

    /// Remembers a forgotten request's number, merging it with the ranges
    /// it touches.
    pub fn insert(&mut self, request: RequestId) {
        let id = request.0;
        if self.contains(request) {
            return;
        }
        let mut first = id;
        let mut last = id;
        if let Some((&before_first, &before_last)) = self.ranges.range(..id).next_back()
            && before_last.checked_add(1) == Some(id)
        {
            self.ranges.remove(&before_first);
            first = before_first;
        }
        if let Some(after_first) = id.checked_add(1)
            && let Some(after_last) = self.ranges.remove(&after_first)
        {
            last = after_last;
        }
        self.ranges.insert(first, last);
        if self.ranges.len() > MAX_FORGOTTEN_ID_RANGES
            && let Some((_, lowest_last)) = self.ranges.pop_first()
        {
            self.floor = Some(
                self.floor
                    .map_or(lowest_last, |floor| floor.max(lowest_last)),
            );
        }
    }

    /// Disjoint ranges kept now.
    pub fn ranges(&self) -> usize {
        self.ranges.len()
    }

    /// The floor, once the cap folded a range into it.
    pub fn floor(&self) -> Option<RequestId> {
        self.floor.map(RequestId)
    }

    pub fn tracked_bytes(&self) -> usize {
        self.ranges.len() * FORGOTTEN_ID_RANGE_RECORD_BYTES
            + std::mem::size_of::<Option<RequestId>>()
    }
}

#[cfg(test)]
#[path = "ended_ids_test.rs"]
mod ended_ids_test;
