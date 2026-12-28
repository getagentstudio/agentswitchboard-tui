//! Whole messages in display order. The side index stores only the wire facts
//! needed to replace an individual item without retaining the original JSON.
use crate::{
    HistoryScope, MessageIdentity, ProjectedMessage, ProjectionLimits, PublishError,
    RetainedWindowSummary, SeenSpan,
    item_decoder::{DecodedItem, ItemPlace},
};
use agentstudio_gateway_contract::session_read_wire::{MessageGroup, SessionPosition};
use std::collections::{BTreeMap, BTreeSet};

impl From<&SessionPosition> for HistoryScope {
    fn from(position: &SessionPosition) -> Self {
        match position {
            SessionPosition::SavedHistory { history_id, .. } => {
                Self::SavedHistory(history_id.clone())
            }
            SessionPosition::InMemoryRun { router_run_id, .. } => {
                Self::InMemoryRun(router_run_id.clone())
            }
        }
    }
}

#[derive(Clone, Default, Debug, Eq, PartialEq)]
pub(crate) struct RetainedWindow {
    pub messages: Vec<ProjectedMessage>,
    places: BTreeMap<String, ItemPlace>,
    pub bytes: usize,
    pub newer_trimmed: bool,
}

pub(crate) enum LiveChange {
    Applied { stable_id: String, evicted: usize },
    OutsideOlder,
    OutsideNewer,
    Missing,
    TooLarge,
}

impl RetainedWindow {
    pub fn summary(&self) -> Option<RetainedWindowSummary> {
        Some(RetainedWindowSummary {
            oldest_id: self.messages.first()?.stable_id.clone(),
            newest_id: self.messages.last()?.stable_id.clone(),
            message_count: self.messages.len(),
            retained_bytes: self.bytes,
            newer_trimmed: self.newer_trimmed,
        })
    }

    pub fn decode(
        groups: Vec<MessageGroup>,
        as_of: &SessionPosition,
    ) -> Result<Self, PublishError> {
        let scope = HistoryScope::from(as_of);
        let mut window = Self::default();
        let mut ids = BTreeSet::new();
        for group in groups {
            let mut items = group.items.iter().map(DecodedItem::decode);
            let first = items
                .next()
                .ok_or(PublishError::InvalidPage("empty message"))??;
            let position = first.place.order;
            if window
                .messages
                .last()
                .is_some_and(|last| last.position >= position)
            {
                return Err(PublishError::InvalidPage("unordered messages"));
            }
            let identity = first.identity(scope.clone());
            let stable_id = identity.stable_id();
            if !ids.insert(stable_id.clone()) {
                return Err(PublishError::InvalidPage("duplicate message"));
            }
            let mut previous = position;
            let mut message = ProjectedMessage {
                identity,
                stable_id,
                turn_id: first.turn_id.clone(),
                position,
                estimated_bytes: 0,
                seen_at_ms: None,
                items: Vec::new(),
            };
            for decoded in std::iter::once(Ok(first)).chain(items) {
                let decoded = decoded?;
                if !message.items.is_empty()
                    && !matches!(&message.identity,MessageIdentity::AssistantGroup{group_id,..}
                    if decoded.usage || decoded.group.as_ref()==Some(group_id))
                {
                    return Err(PublishError::InvalidPage("inconsistent message membership"));
                }
                if decoded.place.order < previous {
                    return Err(PublishError::InvalidPage("unordered items"));
                }
                previous = decoded.place.order;
                if window
                    .places
                    .insert(decoded.item.item_id().to_owned(), decoded.place)
                    .is_some()
                {
                    return Err(PublishError::InvalidPage("duplicate item"));
                }
                message.estimated_bytes += decoded.place.bytes;
                if !decoded.usage {
                    if message.turn_id != decoded.turn_id {
                        message.turn_id = None;
                    }
                    SeenSpan::include(&mut message.seen_at_ms, decoded.first_seen_at_ms);
                }
                message.items.push(decoded.item);
            }
            window.bytes += message.estimated_bytes;
            window.messages.push(message);
        }
        Ok(window)
    }

    pub fn prepend(&mut self, mut earlier: Self) -> Result<(), PublishError> {
        let current: BTreeSet<_> = self.messages.iter().map(|m| &m.stable_id).collect();
        if earlier.places.keys().any(|id| self.places.contains_key(id))
            || earlier
                .messages
                .iter()
                .any(|m| current.contains(&m.stable_id))
        {
            return Err(PublishError::InvalidPage("overlapping pages"));
        }
        earlier.messages.append(&mut self.messages);
        self.messages = earlier.messages;
        self.places.append(&mut earlier.places);
        self.bytes += earlier.bytes;
        Ok(())
    }

    fn over_limit(&self, limits: ProjectionLimits) -> bool {
        self.messages.len() > limits.max_retained_messages()
            || self.bytes > limits.max_retained_bytes()
    }

    fn forget(&mut self, message: ProjectedMessage) {
        self.bytes -= message.estimated_bytes;
        for item in message.items {
            self.places.remove(item.item_id());
        }
    }

    pub fn trim_newest(&mut self, limits: ProjectionLimits) -> usize {
        let original = self.messages.len();
        while self.messages.len() > 1 && self.over_limit(limits) {
            if let Some(message) = self.messages.pop() {
                self.forget(message);
            }
        }
        let evicted = original - self.messages.len();
        self.newer_trimmed |= evicted != 0;
        evicted
    }

    // Around normally fits the ordinary request budget. On an overfull
    // response, stop trimming the newest edge at the hit's entire group.
    pub fn trim_around(
        &mut self,
        limits: ProjectionLimits,
        hit: &str,
    ) -> Result<(usize, bool), PublishError> {
        if !self.over_limit(limits) {
            return Ok((0, false));
        }
        let anchor = self
            .messages
            .iter()
            .position(|m| m.items.iter().any(|i| i.item_id() == hit))
            .ok_or(PublishError::InvalidPage(
                "overfull around page missing hit",
            ))?;
        let original = self.messages.len();
        while self.messages.len() > anchor + 1 && self.over_limit(limits) {
            if let Some(message) = self.messages.pop() {
                self.forget(message);
            }
        }
        let removed = original - self.messages.len();
        self.newer_trimmed |= removed != 0;
        let shifted = self.over_limit(limits);
        self.trim_oldest(limits);
        Ok((removed, shifted))
    }

    pub fn apply(
        &mut self,
        decoded: DecodedItem,
        scope: HistoryScope,
        limits: ProjectionLimits,
    ) -> Result<LiveChange, PublishError> {
        let position = decoded.place.order;
        let item_id = decoded.item.item_id().to_owned();
        let decoded_seen = decoded.first_seen_at_ms.filter(|_| !decoded.usage);
        let identity = decoded.identity(scope);
        let previous = self.places.get(&item_id).copied();
        if previous.is_some_and(|p| p.order != position) {
            return Err(PublishError::InvalidPage("item changed order"));
        }
        // Existing IDs belong to their original group. Resolve that owner before
        // considering a group join so a changed group cannot debit another row.
        let existing = if previous.is_some() {
            self.messages
                .iter()
                .position(|m| m.items.iter().any(|i| i.item_id() == item_id))
        } else {
            self.messages.iter().position(|m| m.identity == identity)
        };
        let join = existing.or_else(|| {
            if !decoded.usage {
                return None;
            }
            let index = self.messages.iter().rposition(|m| m.position < position)?;
            let message = self.messages.get(index)?;
            let last = self.places.get(message.items.last()?.item_id())?;
            (matches!(message.identity, MessageIdentity::AssistantGroup { .. })
                && last.order < position)
                .then_some(index)
        });
        let stable_id = if let Some(index) = join {
            let message = self
                .messages
                .get_mut(index)
                .ok_or(PublishError::InvalidPage("missing retained group"))?;
            if (!decoded.usage && message.identity != identity) || position < message.position {
                return Err(PublishError::InvalidPage("item changed group or start"));
            }
            let old_bytes = previous.map_or(0, |p| p.bytes);
            let size = message.estimated_bytes - old_bytes + decoded.place.bytes;
            if size > limits.max_retained_bytes() {
                return Ok(LiveChange::TooLarge);
            }
            if !decoded.usage && message.turn_id != decoded.turn_id {
                message.turn_id = None;
            }
            if let Some(old) = message.items.iter_mut().find(|i| i.item_id() == item_id) {
                *old = decoded.item;
            } else {
                let at = message.items.partition_point(|i| {
                    self.places
                        .get(i.item_id())
                        .is_some_and(|p| p.order <= position)
                });
                message.items.insert(at, decoded.item);
            }
            message.estimated_bytes = size;
            SeenSpan::include(&mut message.seen_at_ms, decoded_seen);
            self.bytes = self.bytes - old_bytes + decoded.place.bytes;
            message.stable_id.clone()
        } else {
            if self.messages.first().is_some_and(|m| position < m.position) {
                return Ok(LiveChange::OutsideOlder);
            }
            if self.messages.last().is_some_and(|m| position <= m.position) {
                return Ok(LiveChange::Missing);
            }
            if self.newer_trimmed {
                return Ok(LiveChange::OutsideNewer);
            }
            if decoded.place.bytes > limits.max_retained_bytes() {
                return Ok(LiveChange::TooLarge);
            }
            let stable_id = identity.stable_id();
            self.messages.push(ProjectedMessage {
                identity,
                stable_id: stable_id.clone(),
                turn_id: decoded.turn_id,
                position,
                estimated_bytes: decoded.place.bytes,
                seen_at_ms: decoded_seen.map(|at| SeenSpan {
                    earliest: at,
                    latest: at,
                }),
                items: vec![decoded.item],
            });
            self.bytes += decoded.place.bytes;
            stable_id
        };
        self.places.insert(item_id, decoded.place);
        let evicted = self.trim_oldest(limits);
        Ok(LiveChange::Applied { stable_id, evicted })
    }

    fn trim_oldest(&mut self, limits: ProjectionLimits) -> usize {
        let mut evicted = 0;
        while self.over_limit(limits) {
            let oldest = self.messages.remove(0);
            self.forget(oldest);
            evicted += 1;
        }
        evicted
    }
}
