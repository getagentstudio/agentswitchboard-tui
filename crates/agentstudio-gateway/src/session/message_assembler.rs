//! Whole-message assembly (`M14`, `R16`, `R21`): the Gateway reads saved items newest first and
//! answers with the largest newest run of whole messages that fits the message and byte bounds.
//! It never sends a message cut in two and never sends any part of a message that does not fit.

use std::collections::HashMap;

use agentstudio_gateway_contract::observation_records::RawRouterItem;

use super::router_item_view::{MessageKey, MessageMembership, ViewedItem};

/// Candidate `A13` bound: the most item bytes one assembly may hold.
pub const ASSEMBLY_BYTES_CANDIDATE: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AssemblyLimits {
    pub message_limit: u32,
    pub byte_limit: u64,
}

/// What the assembly must reach before it may answer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AssemblyGoal {
    /// As many whole newest messages as the limits allow.
    NewestMessages,
    /// Every whole message from the newest down to and including the message holding this item.
    ThroughItem { item_id: String },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AssemblyProgress {
    NeedOlder,
    Finished,
}

#[derive(Debug, thiserror::Error, Eq, PartialEq)]
#[error("Session source returned items out of descending place order")]
pub struct ItemsOutOfOrder;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AssembledMessages {
    /// Whole messages oldest first; each message's items oldest first, unchanged.
    pub messages: Vec<Vec<RawRouterItem>>,
    /// The oldest place any sent item holds: older pages continue strictly before it.
    pub oldest_sent_place: Option<u64>,
    /// Items read but not sent, newest first, for the derived copy.
    pub unsent_newest_first: Vec<ViewedItem>,
    /// Older items were read but not held (usage readings no page cut could carry): the copy
    /// must resume from the source below the oldest unsent item, not treat history as ending.
    pub unsent_cut_short: bool,
    /// For `ThroughItem`: the hit message's depth below the newest (1 is the newest).
    pub hit_depth: Option<u32>,
    pub bytes: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AssemblyOutcome {
    Assembled(AssembledMessages),
    /// The first whole message is larger than the byte bound; none of it is sent.
    MessageTooLarge {
        needed_bytes: u64,
    },
    /// The goal item's message lies deeper than the message limit.
    HitTooDeep,
    /// History ran out without the goal item.
    HitMissing,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct WholeCut {
    items: usize,
    bytes: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StopReason {
    BytesExceeded,
    MessagesExceeded,
    GoalReached,
    LimitReached,
    Exhausted,
}

pub struct MessageAssembler {
    limits: AssemblyLimits,
    goal: AssemblyGoal,
    read_newest_first: Vec<ViewedItem>,
    keys: Vec<Option<MessageKey>>,
    pending_usage: Vec<usize>,
    /// Where in `read_newest_first` the first usage reading no page cut could carry would have
    /// gone: it and every older pending reading were counted in `bytes` but not held.
    unheld_from: Option<usize>,
    seen_keys: HashMap<MessageKey, ()>,
    message_count: u32,
    /// Bytes of every item read until the assembly finished, held or not.
    bytes: u64,
    /// Bytes of the items this assembly holds (read and kept, plus those read after it finished).
    held_bytes: u64,
    oldest_read: Option<u64>,
    oldest_open_start: Option<u64>,
    goal_key: Option<MessageKey>,
    best: Option<WholeCut>,
    stopped: Option<StopReason>,
    /// Items pushed after the assembly finished, newest first: unsent, kept for the copy.
    after_stop: Vec<ViewedItem>,
}

impl MessageAssembler {
    pub fn new(limits: AssemblyLimits, goal: AssemblyGoal) -> Self {
        Self {
            limits,
            goal,
            read_newest_first: Vec::new(),
            keys: Vec::new(),
            pending_usage: Vec::new(),
            unheld_from: None,
            seen_keys: HashMap::new(),
            message_count: 0,
            bytes: 0,
            held_bytes: 0,
            oldest_read: None,
            oldest_open_start: None,
            goal_key: None,
            best: None,
            stopped: None,
            after_stop: Vec::new(),
        }
    }

    pub fn is_finished(&self) -> bool {
        self.stopped.is_some()
    }

    /// The exclusive place the next older read starts from.
    pub fn oldest_read_place(&self) -> Option<u64> {
        self.oldest_read
    }

    /// Item bytes the assembly holds now: at most the byte limit plus the source read in hand.
    pub fn held_bytes(&self) -> u64 {
        self.held_bytes
    }

    /// Add one item older than every item added before. Once finished, further items are kept
    /// as unsent for the derived copy.
    pub fn push_older(&mut self, item: ViewedItem) -> Result<AssemblyProgress, ItemsOutOfOrder> {
        if self
            .oldest_read
            .is_some_and(|oldest| item.view.order >= oldest)
        {
            return Err(ItemsOutOfOrder);
        }
        // An older item outside an assistant group ends the pending usage readings as messages
        // of their own, and their whole cuts are weighed before this item counts.
        let ends_pending_usage = matches!(
            &item.view.membership,
            MessageMembership::Member { key, .. } if !matches!(key, MessageKey::AssistantGroup(_))
        );
        if self.stopped.is_none() && ends_pending_usage {
            self.settle_usage_as_own_messages();
        }
        self.oldest_read = Some(item.view.order);
        let item_bytes = item.view.byte_len as u64;
        if self.stopped.is_some() {
            self.held_bytes += item_bytes;
            self.after_stop.push(item);
            return Ok(AssemblyProgress::Finished);
        }
        let index = self.read_newest_first.len();
        self.bytes += item_bytes;
        let key = match &item.view.membership {
            MessageMembership::Member { key, start } => {
                if let MessageKey::AssistantGroup(_) = key {
                    self.oldest_open_start = Some(
                        self.oldest_open_start
                            .map_or(*start, |open| open.min(*start)),
                    );
                    for usage in std::mem::take(&mut self.pending_usage) {
                        if let Some(slot) = self.keys.get_mut(usage) {
                            *slot = Some(key.clone());
                        }
                    }
                }
                self.count_message(key);
                Some(key.clone())
            }
            MessageMembership::JoinsOlderAssistant => {
                // Every cut that carries this reading carries all read before it, so past the
                // byte limit no page can send it, whichever message it turns out to belong to:
                // it is counted but not held, and nor is any older pending reading (`M14`).
                // The run's membership is still decided by the item below it (`R35`).
                if self.unheld_from.is_some() || self.bytes > self.limits.byte_limit {
                    self.unheld_from.get_or_insert(index);
                    self.evaluate();
                    return Ok(self.progress());
                }
                self.pending_usage.push(index);
                None
            }
        };
        if let AssemblyGoal::ThroughItem { item_id } = &self.goal
            && *item_id == item.view.id
        {
            self.goal_key = key.clone();
        }
        self.keys.push(key);
        self.held_bytes += item_bytes;
        self.read_newest_first.push(item);
        self.evaluate();
        Ok(self.progress())
    }

    /// The source's next older item alone exceeds the byte limit: the read ends there as a byte
    /// overflow, keeping the best whole cut already read. `needed_bytes` is that item's size.
    pub fn older_item_too_large(&mut self, needed_bytes: u64) {
        if self.stopped.is_some() {
            return;
        }
        self.bytes = self.bytes.saturating_add(needed_bytes);
        self.stopped = Some(StopReason::BytesExceeded);
    }

    /// The source has nothing older: every message read so far is whole.
    pub fn history_exhausted(&mut self) {
        if self.stopped.is_some() {
            return;
        }
        self.settle_usage_as_own_messages();
        if self.stopped.is_some() {
            return;
        }
        self.oldest_open_start = None;
        self.evaluate();
        if self.stopped.is_none() {
            self.stopped = Some(StopReason::Exhausted);
        }
    }

    pub fn finish(self) -> AssemblyOutcome {
        let goal_reached = self.stopped == Some(StopReason::GoalReached);
        match (&self.goal, self.best) {
            (AssemblyGoal::ThroughItem { .. }, _) if !goal_reached => match self.stopped {
                Some(StopReason::BytesExceeded) => AssemblyOutcome::MessageTooLarge {
                    needed_bytes: self.bytes,
                },
                Some(StopReason::MessagesExceeded) => AssemblyOutcome::HitTooDeep,
                _ => AssemblyOutcome::HitMissing,
            },
            (_, None) if self.bytes == 0 => AssemblyOutcome::Assembled(AssembledMessages {
                messages: Vec::new(),
                oldest_sent_place: None,
                unsent_newest_first: Vec::new(),
                unsent_cut_short: false,
                hit_depth: None,
                bytes: 0,
            }),
            (_, None) => AssemblyOutcome::MessageTooLarge {
                needed_bytes: self.bytes,
            },
            (_, Some(cut)) => AssemblyOutcome::Assembled(self.assemble(cut)),
        }
    }

    /// Pending usage readings with no assistant group directly older are messages of their own.
    /// Settled newest first, each one closes a whole cut just after it, so a page may end
    /// between them instead of taking or refusing them all at once.
    fn settle_usage_as_own_messages(&mut self) {
        let unheld_follow = self.unheld_from.is_some();
        for usage in std::mem::take(&mut self.pending_usage) {
            if self.stopped.is_some() {
                break;
            }
            let Some(item) = self.read_newest_first.get(usage) else {
                continue;
            };
            let key = MessageKey::Item(item.view.id.clone());
            let order = item.view.order;
            self.count_message(&key);
            if let Some(slot) = self.keys.get_mut(usage) {
                *slot = Some(key);
            }
            let bytes = self
                .read_newest_first
                .iter()
                .take(usage + 1)
                .map(|read| read.view.byte_len as u64)
                .sum();
            if bytes > self.limits.byte_limit {
                self.stopped = Some(StopReason::BytesExceeded);
                break;
            }
            self.weigh_cut(usage + 1, bytes, Some(order));
        }
        // The unheld readings below are their own messages too, each past the byte limit.
        if unheld_follow && self.stopped.is_none() {
            self.stopped = Some(StopReason::BytesExceeded);
        }
    }

    fn count_message(&mut self, key: &MessageKey) {
        if self.seen_keys.insert(key.clone(), ()).is_none() {
            self.message_count += 1;
        }
    }

    /// Whether a cut whose oldest read place is `oldest` ends between whole messages.
    fn is_whole(&self, oldest: Option<u64>) -> bool {
        self.pending_usage.is_empty()
            && match (self.oldest_open_start, oldest) {
                (Some(start), Some(oldest)) => oldest <= start,
                _ => true,
            }
    }

    fn evaluate(&mut self) {
        if self.bytes > self.limits.byte_limit {
            // Pending usage readings are decided by the next older item: as their own messages
            // a newer one may still fit, so the read goes on until that item settles them. The
            // readings past the byte limit on the way are counted, not held (`push_older`).
            if self.pending_usage.is_empty() {
                self.stopped = Some(StopReason::BytesExceeded);
            }
            return;
        }
        self.weigh_cut(self.read_newest_first.len(), self.bytes, self.oldest_read);
    }

    /// Weigh the cut after the newest `items` read items: stop past the message limit, else
    /// keep it as the best whole cut and stop once the goal or the limit is reached.
    fn weigh_cut(&mut self, items: usize, bytes: u64, oldest: Option<u64>) {
        if self.message_count > self.limits.message_limit {
            self.stopped = Some(StopReason::MessagesExceeded);
            return;
        }
        if !self.is_whole(oldest) {
            return;
        }
        self.best = Some(WholeCut { items, bytes });
        match self.goal {
            AssemblyGoal::ThroughItem { .. } if self.goal_key.is_some() => {
                self.stopped = Some(StopReason::GoalReached);
            }
            AssemblyGoal::NewestMessages if self.message_count == self.limits.message_limit => {
                self.stopped = Some(StopReason::LimitReached);
            }
            _ => {}
        }
    }

    fn progress(&self) -> AssemblyProgress {
        if self.stopped.is_some() {
            AssemblyProgress::Finished
        } else {
            AssemblyProgress::NeedOlder
        }
    }

    fn assemble(mut self, cut: WholeCut) -> AssembledMessages {
        let mut unsent_newest_first = self.read_newest_first.split_off(cut.items);
        // The copy needs one unbroken run below the page: unsent ends where reading stopped
        // being held, and the copy reads on from the source there.
        let unsent_cut_short = self.unheld_from.is_some();
        match self.unheld_from {
            Some(unheld) => unsent_newest_first.truncate(unheld.saturating_sub(cut.items)),
            None => unsent_newest_first.append(&mut self.after_stop),
        }
        let mut messages: Vec<(MessageKey, Vec<ViewedItem>)> = Vec::new();
        let mut index_of: HashMap<MessageKey, usize> = HashMap::new();
        // Newest first in, so each message's first appearance is its newest item.
        for (item, key) in self.read_newest_first.into_iter().zip(self.keys) {
            let Some(key) = key else { continue };
            match index_of.get(&key).and_then(|&slot| messages.get_mut(slot)) {
                Some((_, items)) => items.push(item),
                None => {
                    index_of.insert(key.clone(), messages.len());
                    messages.push((key, vec![item]));
                }
            }
        }
        for (_, items) in &mut messages {
            items.reverse();
        }
        messages.sort_by_key(|(_, items)| items.first().map_or(0, |item| item.view.order));
        let hit_depth = self.goal_key.as_ref().and_then(|goal| {
            let position = messages.iter().position(|(key, _)| key == goal)?;
            u32::try_from(messages.len() - position).ok()
        });
        let oldest_sent_place = messages
            .first()
            .and_then(|(_, items)| items.first())
            .map(|item| item.view.order);
        AssembledMessages {
            messages: messages
                .into_iter()
                .map(|(_, items)| items.into_iter().map(|viewed| viewed.item).collect())
                .collect(),
            oldest_sent_place,
            unsent_newest_first,
            unsent_cut_short,
            hit_depth,
            bytes: cut.bytes,
        }
    }
}

#[cfg(test)]
#[path = "message_assembler_test.rs"]
pub(crate) mod tests;

#[cfg(test)]
#[path = "message_assembler_property_test.rs"]
mod property_tests;
