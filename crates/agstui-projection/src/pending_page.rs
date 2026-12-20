//! Observation state belongs to a single read. Only a fresh cut can replace
//! saved rows, so only that kind of read needs a replay buffer.
use crate::{
    OlderEdge, PageTicket, ProjectionLimits, PublishError,
    item_decoder::DecodedItem,
    retained_window::{LiveChange, RetainedWindow},
};
use agentstudio_gateway_contract::session_read_wire::{
    DecimalPosition, PageSelector, SessionPosition,
};

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct PendingPage {
    pub ticket: PageTicket,
    pub read: PendingRead,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum PendingRead {
    Older {
        before: DecimalPosition,
    },
    Fresh {
        around_item: Option<String>,
        live: PendingLive,
    },
}

impl PendingPage {
    pub fn new(ticket: PageTicket, selector: &PageSelector) -> Self {
        let read = match selector {
            PageSelector::OlderThan { before, .. } => PendingRead::Older { before: *before },
            PageSelector::Around { hit } => PendingRead::Fresh {
                around_item: Some(hit.item_id.clone()),
                live: PendingLive::default(),
            },
            PageSelector::Newest | PageSelector::NewestThroughHit { .. } => PendingRead::Fresh {
                around_item: None,
                live: PendingLive::default(),
            },
        };
        Self { ticket, read }
    }

    pub fn fresh_live(&mut self) -> Option<&mut PendingLive> {
        match &mut self.read {
            PendingRead::Fresh { live, .. } => Some(live),
            PendingRead::Older { .. } => None,
        }
    }

    // A caller abandoning a read after saved events arrived has lost part of
    // the tail. It must complete a fresh read before appending to the old rows.
    pub fn has_unpublished_events(&self) -> bool {
        match &self.read {
            PendingRead::Older { .. } => false,
            PendingRead::Fresh {
                live: PendingLive::Stale,
                ..
            } => true,
            PendingRead::Fresh {
                live: PendingLive::Collecting { items, .. },
                ..
            } => !items.is_empty(),
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum PendingLive {
    Collecting {
        items: Vec<DecodedItem>,
        bytes: usize,
    },
    Stale,
}

impl Default for PendingLive {
    fn default() -> Self {
        Self::Collecting {
            items: Vec::new(),
            bytes: 0,
        }
    }
}

impl PendingLive {
    pub fn push(&mut self, item: DecodedItem, limits: ProjectionLimits) {
        let Self::Collecting { items, bytes } = self else {
            return;
        };
        if items.len() >= limits.max_retained_messages()
            || item.place.bytes > limits.max_retained_bytes() - *bytes
        {
            *self = Self::Stale;
            return;
        }
        *bytes += item.place.bytes;
        items.push(item);
    }

    // Validate replay on the candidate window. An inconsistent item can still
    // reject the reply without exposing a partially replaced transcript.
    pub fn replay(
        self,
        incoming: &mut RetainedWindow,
        as_of: &SessionPosition,
        older: &mut OlderEdge,
        limits: ProjectionLimits,
        around: bool,
    ) -> Result<Option<&'static str>, PublishError> {
        let Self::Collecting { items, .. } = self else {
            return Ok(Some("stale fresh cut"));
        };
        if around || incoming.newer_trimmed {
            return Ok(None);
        }
        for item in items {
            match incoming.apply(item, as_of.into(), limits)? {
                LiveChange::OutsideOlder | LiveChange::OutsideNewer => {}
                LiveChange::Applied { evicted, .. } => {
                    if evicted > 0
                        && let Some(first) = incoming.messages.first()
                    {
                        *older = OlderEdge::LiveEvicted {
                            oldest_retained: first.position,
                        };
                    }
                }
                LiveChange::Missing => return Ok(Some("in-range live item absent from window")),
                LiveChange::TooLarge => return Ok(Some("live message exceeds retained bytes")),
            }
        }
        Ok(None)
    }
}
