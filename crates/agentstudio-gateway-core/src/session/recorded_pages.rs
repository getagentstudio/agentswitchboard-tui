//! How the scripted source answers one page read: pins name a history epoch and the event a
//! page is read as of, so a continuation reads every item's body as of that event.

use agentstudio_gateway_contract::{
    observation_records::{Cursor, OrderedRecord},
    session_read_wire::{
        DecimalPosition, HitMatch, PageEdge, SearchHitRef, SessionPosition, StartAgainReason,
    },
};

use super::recorded_history::{
    SavedItem, Window, items_as_of, messages_newest_first, newest_window,
};
use crate::session::session_source::{
    SourcePage, SourcePageOutcome, SourcePageRequest, SourcePageSelector,
};

/// Whole messages on each side of a hit in an `Around` page.
const AROUND_MESSAGES_EACH_SIDE: usize = 3;

pub fn history_id(epoch: u64) -> String {
    format!("history-{epoch}")
}

/// The scripted session is always running: one in-memory run per history epoch.
pub fn router_run_id(epoch: u64) -> String {
    format!("run-{epoch}")
}

fn pin_id(epoch: u64, as_of: u64) -> String {
    format!("pin-{epoch}-{as_of}")
}

fn parse_pin(pin: &str) -> Option<(u64, u64)> {
    let (epoch, as_of) = pin.strip_prefix("pin-")?.split_once('-')?;
    Some((epoch.parse().ok()?, as_of.parse().ok()?))
}

fn saved_position(epoch: u64, event: u64) -> SessionPosition {
    SessionPosition::SavedHistory {
        history_id: history_id(epoch),
        event: DecimalPosition(event),
    }
}

/// Answer one page read against the saved records as of `cursor`.
pub fn page_outcome(
    cursor: Cursor,
    records: &[OrderedRecord],
    request: &SourcePageRequest,
) -> SourcePageOutcome {
    let (as_of, before) = match &request.selector {
        SourcePageSelector::Newest => (cursor.sequence, None),
        SourcePageSelector::OlderThan { pin_id, before } => match parse_pin(pin_id) {
            Some((epoch, as_of)) if epoch == cursor.epoch && as_of <= cursor.sequence => {
                (as_of, Some(before.0))
            }
            Some((epoch, _)) if epoch != cursor.epoch => {
                return SourcePageOutcome::StartAgain(StartAgainReason::HistoryReplaced);
            }
            _ => return SourcePageOutcome::StartAgain(StartAgainReason::PinExpired),
        },
        SourcePageSelector::Around { hit } => return around(cursor, records, hit),
    };
    let items = items_as_of(records, as_of);
    match newest_window(&items, before, request.item_limit, request.max_bytes) {
        Window::FirstItemTooLarge { needed_bytes } => {
            SourcePageOutcome::ItemTooLarge { needed_bytes }
        }
        Window::Items { items, older } => SourcePageOutcome::Page(SourcePage {
            pin_id: pin_id(cursor.epoch, as_of),
            as_of: saved_position(cursor.epoch, as_of),
            items: items.into_iter().map(|saved| saved.item).collect(),
            older,
            newer: PageEdge::Exhausted,
            hit: None,
        }),
    }
}

/// The hit's message with up to three whole messages on each side, as of the current event.
fn around(cursor: Cursor, records: &[OrderedRecord], hit: &SearchHitRef) -> SourcePageOutcome {
    let items = items_as_of(records, cursor.sequence);
    let found = items.iter().find(|saved| saved.view.id == hit.item_id);
    let (Some(found), true) = (found, hit.history_id == history_id(cursor.epoch)) else {
        return SourcePageOutcome::HitExpired;
    };
    let messages = messages_newest_first(&items);
    let Some(at) = messages
        .iter()
        .position(|(_, ids)| ids.contains(&found.view.id))
    else {
        return SourcePageOutcome::HitExpired;
    };
    let newest = at.saturating_sub(AROUND_MESSAGES_EACH_SIDE);
    let oldest = (at + AROUND_MESSAGES_EACH_SIDE).min(messages.len().saturating_sub(1));
    let Some(nearby) = messages.get(newest..=oldest) else {
        return SourcePageOutcome::HitExpired;
    };
    let wanted: Vec<&String> = nearby.iter().flat_map(|(_, ids)| ids).collect();
    let window: Vec<&SavedItem> = items
        .iter()
        .filter(|saved| wanted.contains(&&saved.view.id))
        .collect();
    let edge = |more: bool, place: Option<u64>| match (more, place) {
        (true, Some(place)) => PageEdge::More {
            from: DecimalPosition(place),
        },
        _ => PageEdge::Exhausted,
    };
    SourcePageOutcome::Page(SourcePage {
        pin_id: pin_id(cursor.epoch, cursor.sequence),
        as_of: saved_position(cursor.epoch, cursor.sequence),
        older: edge(
            oldest + 1 < messages.len(),
            window.first().map(|saved| saved.view.order),
        ),
        newer: edge(newest > 0, window.last().map(|saved| saved.view.order)),
        items: window.into_iter().map(|saved| saved.item.clone()).collect(),
        hit: Some(if found.revision > hit.revision.0 {
            HitMatch::Changed
        } else {
            HitMatch::Unchanged
        }),
    })
}
