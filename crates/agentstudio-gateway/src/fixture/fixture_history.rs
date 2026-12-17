//! The scripted source's saved history as Router items: every saved revision with its event,
//! read as of a pin for pages and searched as of the current event.

use std::collections::{BTreeMap, HashMap};

use agentstudio_gateway_contract::{
    observation_records::{OrderedRecord, RawRouterItem, TranscriptEvent, TranscriptItemKind},
    session_read_wire::{DecimalPosition, PageEdge, SearchMatchedField},
};
use serde::Deserialize;
use serde_json::value::RawValue;

use crate::session::router_item_view::{MessageKey, MessageMembership, RouterItemView};

/// One saved item at its latest revision as of some event.
#[derive(Clone, Debug)]
pub struct SavedItem {
    pub revision: u64,
    pub view: RouterItemView,
    pub item: RawRouterItem,
}

/// Every item's latest revision at or before `as_of`, oldest place first.
pub fn items_as_of(records: &[OrderedRecord], as_of: u64) -> Vec<SavedItem> {
    let mut latest: HashMap<String, SavedItem> = HashMap::new();
    let mut legacy_places: HashMap<String, u64> = HashMap::new();
    for record in records.iter().filter(|record| record.sequence <= as_of) {
        let Some(item) = router_item(record, &mut legacy_places) else {
            continue;
        };
        let Ok(view) = RouterItemView::read(&item) else {
            continue;
        };
        latest.insert(
            view.id.clone(),
            SavedItem {
                revision: record.sequence,
                view,
                item,
            },
        );
    }
    let by_place: BTreeMap<u64, SavedItem> = latest
        .into_values()
        .map(|saved| (saved.view.order, saved))
        .collect();
    by_place.into_values().collect()
}

/// The Router item a record saves. Stage 1 notice records are shown as session notices at
/// the place of their first event, so the page and the live stream name the same message.
fn router_item(
    record: &OrderedRecord,
    legacy_places: &mut HashMap<String, u64>,
) -> Option<RawRouterItem> {
    match &record.event {
        TranscriptEvent::SessionItem { item } => Some(item.clone()),
        TranscriptEvent::ItemStarted { item } | TranscriptEvent::ItemUpdated { item } => {
            let text = item.text.as_ref()?;
            let place = *legacy_places
                .entry(item.item_id.clone())
                .or_insert(record.sequence);
            let id = serde_json::to_string(&item.item_id).ok()?;
            let text = serde_json::to_string(text).ok()?;
            let body = match item.kind {
                TranscriptItemKind::UserMessage => format!(
                    r#"{{"kind":"user","body":{{"kind":"message","sender":"","text":{{"cut":false,"text":{text}}}}}}}"#
                ),
                TranscriptItemKind::AgentMessage => format!(
                    r#"{{"kind":"assistant","group":{{"id":{id},"order":"{place}"}},"body":{{"kind":"message","text":{{"cut":false,"text":{text}}}}}}}"#
                ),
                TranscriptItemKind::Notice => {
                    format!(r#"{{"kind":"session","body":{{"kind":"notice","text":{text}}}}}"#)
                }
            };
            let json = format!(
                r#"{{"id":{id},"turn":null,"order":"{place}","firstSeenAtMs":1700000000000,"body":{body}}}"#
            );
            RawValue::from_string(json)
                .ok()
                .map(RawRouterItem::from_raw)
        }
        _ => None,
    }
}

/// A source page window: the newest items strictly older than `before` (or the newest items
/// when `before` is `None`) up to the item and byte limits, oldest first.
pub enum Window {
    Items {
        items: Vec<SavedItem>,
        older: PageEdge,
    },
    FirstItemTooLarge {
        needed_bytes: u64,
    },
}

pub fn newest_window(
    items: &[SavedItem],
    before: Option<u64>,
    item_limit: u32,
    max_bytes: u32,
) -> Window {
    let eligible: Vec<&SavedItem> = items
        .iter()
        .filter(|saved| before.is_none_or(|place| saved.view.order < place))
        .collect();
    let item_limit = usize::try_from(item_limit).unwrap_or(usize::MAX);
    let mut taken: Vec<SavedItem> = Vec::new();
    let mut bytes = 0_u64;
    for saved in eligible.iter().rev() {
        let size = saved.view.byte_len as u64;
        if taken.is_empty() && size > u64::from(max_bytes) {
            return Window::FirstItemTooLarge { needed_bytes: size };
        }
        if taken.len() >= item_limit || bytes + size > u64::from(max_bytes) {
            break;
        }
        bytes += size;
        taken.push((*saved).clone());
    }
    taken.reverse();
    let older = match taken.first() {
        Some(oldest) if eligible.len() > taken.len() => PageEdge::More {
            from: DecimalPosition(oldest.view.order),
        },
        _ => PageEdge::Exhausted,
    };
    Window::Items {
        items: taken,
        older,
    }
}

/// The whole messages of a history, newest first, each with its item ids. A usage reading
/// joins the assistant group directly older than it; otherwise it is a message of its own, as
/// the page assembler groups it.
pub fn messages_newest_first(items: &[SavedItem]) -> Vec<(MessageKey, Vec<String>)> {
    let own_messages = |pending: &mut Vec<String>| {
        pending
            .drain(..)
            .map(|id| (MessageKey::Item(id.clone()), vec![id]))
            .collect::<Vec<_>>()
    };
    let mut messages: Vec<(MessageKey, Vec<String>)> = Vec::new();
    let mut index_of: HashMap<MessageKey, usize> = HashMap::new();
    let mut pending_usage: Vec<String> = Vec::new();
    for saved in items.iter().rev() {
        let key = match &saved.view.membership {
            MessageMembership::Member { key, .. } => key.clone(),
            MessageMembership::JoinsOlderAssistant => {
                pending_usage.push(saved.view.id.clone());
                continue;
            }
        };
        if !matches!(key, MessageKey::AssistantGroup(_)) {
            messages.extend(own_messages(&mut pending_usage));
        }
        let slot = *index_of.entry(key.clone()).or_insert_with(|| {
            messages.push((key.clone(), Vec::new()));
            messages.len() - 1
        });
        let Some((_, ids)) = messages.get_mut(slot) else {
            continue;
        };
        ids.push(saved.view.id.clone());
        if matches!(key, MessageKey::AssistantGroup(_)) {
            ids.append(&mut pending_usage);
        }
    }
    messages.extend(own_messages(&mut pending_usage));
    messages
}

/// The text a search may match, with the field it came from. A tool's output is never searched.
pub fn searchable_text(item: &RawRouterItem) -> Option<(SearchMatchedField, String)> {
    #[derive(Deserialize)]
    struct Text {
        text: String,
    }
    #[derive(Deserialize)]
    struct Call {
        title: Option<Text>,
    }
    #[derive(Deserialize)]
    struct Inner {
        kind: String,
        text: Option<Text>,
        call: Option<Call>,
    }
    #[derive(Deserialize)]
    struct Body {
        kind: String,
        body: Option<Inner>,
    }
    #[derive(Deserialize)]
    struct Head {
        body: Body,
    }
    let head: Head = serde_json::from_str(item.as_str()).ok()?;
    let inner = head.body.body?;
    match (head.body.kind.as_str(), inner.kind.as_str()) {
        ("user", _) => Some((SearchMatchedField::UserMessage, inner.text?.text)),
        ("assistant", "message" | "thinking") => {
            Some((SearchMatchedField::AssistantText, inner.text?.text))
        }
        ("assistant", "toolCall") => {
            Some((SearchMatchedField::ToolRequest, inner.call?.title?.text))
        }
        _ => None,
    }
}

/// A bounded snippet around the first case-insensitive match of `words`.
pub fn snippet_around(text: &str, words: &str) -> Option<String> {
    let lower = text.to_lowercase();
    let at = lower.find(&words.to_lowercase())?;
    // Lower-casing can change byte lengths outside ASCII; then the snippet starts at the top.
    let at = if lower.len() == text.len() { at } else { 0 };
    let start = text
        .char_indices()
        .map(|(index, _)| index)
        .take_while(|index| *index + 60 <= at)
        .last()
        .unwrap_or(0);
    Some(text.get(start..)?.chars().take(160).collect())
}

#[cfg(test)]
#[path = "fixture_history_test.rs"]
mod tests;
