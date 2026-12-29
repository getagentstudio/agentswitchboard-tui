//! The fake Router's sessions and the replies it builds from them, with the
//! Router's own published types at the pinned revision (`switchboard-session-calls`,
//! `-payloads`, `workspace-ids` at 43cb9f7dc), so every byte it sends is a
//! shape the real `/mcp/session` sends.
//!
//! A session's events are its items in order: item N is saved at event N, so
//! a page read as of event N holds items 1..=N. A saved history keeps its
//! history across a Router restart; an in-memory run gets a new run and a
//! new history.

use std::num::NonZeroU32;

use switchboard_session_calls::{
    AuthorizedSessionEnding, FollowEnd, FollowFrame, FollowStart, FrameOrdinal, HitMatch,
    InspectBody, InspectResponse, IssuedPosition, MachineReadEnding, PageBody, PageEdge,
    PageResponse, SearchBody, SearchHit, SearchHitRef, SearchMatchedField, SearchNext,
    SearchResponse, SessionCallResponse, SessionPosition, SessionReadEnding, SessionReadiness,
    SessionTargetError, StartAgainReason,
};
use switchboard_session_payloads::{
    BoundedText, FirstSeenAtMs, Item, ItemBody, ItemId, ItemOrder, PartId, SessionEventEncoding,
    SessionEventPayload, SessionEventRecord, UserBody,
};
use workspace_capability_ticket::WorkspaceId;
use workspace_ids::{HistoryId, PinId, RouterRunId, SearchResultId, SessionReadAddress};

use crate::central_ticket_fixture::{UTC_START_MS, v7_text};

/// What a page reply takes beyond its items, as the fake Router counts it.
const REPLY_OVERHEAD_BYTES: u64 = 1024;

/// How a session's events are kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionKeeping {
    /// Saved: a Router restart keeps the history and its positions.
    Saved,
    /// One in-memory run: a restart ends it, and its positions with it.
    InMemory,
}

/// One session the fake Router holds.
#[derive(Clone, Debug)]
pub struct FakeSession {
    pub session_id: String,
    /// `None` for a session that is local to this Mac: in no workspace.
    pub workspace: Option<WorkspaceId>,
    pub keeping: SessionKeeping,
    pub history_id: HistoryId,
    pub run_id: RouterRunId,
    pub items: Vec<Item>,
    index: u16,
}

impl FakeSession {
    /// A session of `count` small messages, `message N` at place N.
    pub fn new(
        session_id: &str,
        index: u16,
        workspace: Option<WorkspaceId>,
        keeping: SessionKeeping,
        count: u64,
    ) -> Self {
        Self {
            session_id: session_id.to_owned(),
            workspace,
            keeping,
            history_id: v7_text(0x48, index).parse().unwrap(),
            run_id: v7_text(0x52, 0).parse().unwrap(),
            items: (1..=count)
                .map(|order| message_item(order, &format!("message {order}")))
                .collect(),
            index,
        }
    }

    /// The newest saved event: the count of items.
    pub fn newest(&self) -> u64 {
        u64::try_from(self.items.len()).unwrap()
    }

    /// The exact position of `event` in this session.
    pub fn position(&self, event: u64) -> SessionPosition {
        let event = IssuedPosition::from(event);
        match self.keeping {
            SessionKeeping::Saved => SessionPosition::SavedHistory {
                history_id: self.history_id.clone(),
                event,
            },
            SessionKeeping::InMemory => SessionPosition::InMemoryRun {
                router_run_id: self.run_id.clone(),
                event,
            },
        }
    }

    /// The Router restarted for the `restarts`-th time: an in-memory run is
    /// over, and its history with it.
    pub fn after_restart(&mut self, restarts: u16) {
        self.run_id = v7_text(0x52, restarts).parse().unwrap();
        if self.keeping == SessionKeeping::InMemory {
            self.history_id = v7_text(0x48, self.index + 0x100 * restarts)
                .parse()
                .unwrap();
        }
    }

    /// The item at place `order`, if the session holds one.
    pub fn item(&self, order: u64) -> Option<&Item> {
        self.items.iter().find(|item| item.order.get() == order)
    }
}

/// A user message at place `order`.
pub fn message_item(order: u64, text: &str) -> Item {
    Item {
        id: format!("item-{order:04}").parse::<ItemId>().unwrap(),
        turn: None,
        order: ItemOrder::from(order),
        first_seen_at_ms: FirstSeenAtMs::try_from(UTC_START_MS + order).unwrap(),
        body: ItemBody::User {
            body: UserBody::Message {
                text: BoundedText::whole(text),
                sender: String::new(),
                display_alias: None,
                body_ref: None,
            },
        },
    }
}

/// A user message at place `order` whose encoding is exactly
/// `encoded_bytes` long.
pub fn sized_item(order: u64, encoded_bytes: usize) -> Item {
    let empty = item_bytes(&message_item(order, "")).len();
    message_item(order, &"x".repeat(encoded_bytes - empty))
}

/// An item's bytes as the Router encodes it.
pub fn item_bytes(item: &Item) -> String {
    serde_json::to_string(item).unwrap()
}

/// The text of a user message.
pub fn item_text(item: &Item) -> &str {
    match &item.body {
        ItemBody::User {
            body: UserBody::Message { text, .. },
        } => text.text(),
        _ => "",
    }
}

/// Which slice of a session a page reads.
#[derive(Clone, Copy, Debug)]
pub enum PageWindow {
    Newest,
    OlderThan(u64),
    Around(u64),
}

/// The items of one page and what lies past each edge.
pub struct PageCut {
    pub items: Vec<Item>,
    pub older: PageEdge,
    pub newer: PageEdge,
}

fn cost(item: &Item) -> u64 {
    u64::try_from(item_bytes(item).len()).unwrap() + 1
}

/// The page `window` of `items` as of `as_of`, within `limit` items and
/// `max_bytes`; `Err(needed)` when its first item alone does not fit. A
/// `whole_history` Router ignores both bounds (a wrong build).
pub fn cut_page(
    items: &[Item],
    as_of: u64,
    window: PageWindow,
    limit: u32,
    max_bytes: u32,
    whole_history: bool,
) -> Result<PageCut, u64> {
    let visible: Vec<&Item> = items
        .iter()
        .filter(|item| item.order.get() <= as_of)
        .collect();
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let budget = u64::from(max_bytes);
    let mut chosen: Vec<&Item> = Vec::new();
    let mut spent = REPLY_OVERHEAD_BYTES;
    let mut take = |item: &Item, chosen: &mut Vec<&Item>| -> bool {
        if whole_history {
            return true;
        }
        if chosen.len() >= limit || spent + cost(item) > budget {
            return false;
        }
        spent += cost(item);
        true
    };
    let candidates: Vec<&Item> = match window {
        PageWindow::Newest => visible.iter().rev().copied().collect(),
        PageWindow::OlderThan(before) => visible
            .iter()
            .rev()
            .filter(|item| item.order.get() < before)
            .copied()
            .collect(),
        PageWindow::Around(target) => {
            let at = visible
                .iter()
                .position(|item| item.order.get() == target)
                .unwrap();
            let mut around = vec![visible[at]];
            for step in 1..visible.len() {
                if let Some(newer) = visible.get(at + step) {
                    around.push(newer);
                }
                if let Some(older) = at.checked_sub(step).and_then(|index| visible.get(index)) {
                    around.push(older);
                }
            }
            around
        }
    };
    for (index, item) in candidates.into_iter().enumerate() {
        if take(item, &mut chosen) {
            chosen.push(item);
        } else if index == 0 {
            return Err(cost(item) + REPLY_OVERHEAD_BYTES);
        } else {
            break;
        }
    }
    chosen.sort_by_key(|item| item.order);
    let (older, newer) = match (chosen.first(), chosen.last()) {
        (Some(first), Some(last)) => (
            if first.order.get() > 1 {
                PageEdge::More { from: first.order }
            } else {
                PageEdge::Exhausted
            },
            if last.order.get() < as_of {
                PageEdge::More { from: last.order }
            } else {
                PageEdge::Exhausted
            },
        ),
        _ => (PageEdge::Exhausted, PageEdge::Exhausted),
    };
    Ok(PageCut {
        items: chosen.into_iter().cloned().collect(),
        older,
        newer,
    })
}

/// A page reply.
pub fn page_reply(
    address: SessionReadAddress,
    pin_id: PinId,
    history_id: HistoryId,
    as_of: u64,
    cut: PageCut,
    hit: Option<HitMatch>,
) -> String {
    let reply: PageResponse = SessionCallResponse::Ok {
        address,
        waiting_prompts: Vec::new(),
        unreadable_waiting: None,
        body: PageBody {
            open_turn_id: None,
            pin_id,
            history_id,
            as_of: IssuedPosition::from(as_of),
            items: cut.items,
            older: cut.older,
            newer: cut.newer,
            hit,
        },
    };
    serde_json::to_string(&reply).unwrap()
}

/// The page's first item does not fit the caller's budget.
pub fn too_large_reply(address: SessionReadAddress, needed_bytes: u64) -> String {
    let reply: PageResponse = SessionCallResponse::TargetError {
        address,
        error: SessionTargetError::ItemTooLarge {
            needed_bytes: NonZeroU32::new(u32::try_from(needed_bytes).unwrap()).unwrap(),
        },
    };
    serde_json::to_string(&reply).unwrap()
}

/// The reader must start again.
pub fn start_again_reply(address: SessionReadAddress, reason: StartAgainReason) -> String {
    let reply: PageResponse = SessionCallResponse::Ending {
        ending: SessionReadEnding::Authorized {
            ending: AuthorizedSessionEnding::StartAgain { address, reason },
        },
    };
    serde_json::to_string(&reply).unwrap()
}

/// The Router's one refusal: the same bytes whatever the reason.
pub fn refused_reply() -> String {
    let reply: PageResponse = SessionCallResponse::Ending {
        ending: SessionReadEnding::Refused,
    };
    serde_json::to_string(&reply).unwrap()
}

/// What inspect finds: a session kept by an in-memory run is running in that run; a saved
/// session here has no agent program running it.
pub fn inspect_reply(address: SessionReadAddress, session: &FakeSession) -> String {
    let saved_head = IssuedPosition::from(session.newest());
    let readiness = match session.keeping {
        SessionKeeping::InMemory => SessionReadiness::Live {
            history_id: session.history_id.clone(),
            saved_head,
            router_run_id: session.run_id.clone(),
        },
        SessionKeeping::Saved => SessionReadiness::SavedNotLoaded {
            history_id: session.history_id.clone(),
            saved_head,
        },
    };
    let reply: InspectResponse = SessionCallResponse::Ok {
        address,
        waiting_prompts: Vec::new(),
        unreadable_waiting: None,
        body: InspectBody { readiness },
    };
    serde_json::to_string(&reply).unwrap()
}

/// One hit for every admitted session's message holding `words`.
pub fn search_reply(
    result_index: u16,
    machine_id: &workspace_ids::MachineId,
    admitted: &[&FakeSession],
    words: &str,
) -> String {
    let hits = admitted
        .iter()
        .flat_map(|session| {
            session
                .items
                .iter()
                .filter(|item| item_text(item).contains(words))
                .map(|item| SearchHit {
                    address: SessionReadAddress {
                        machine_id: machine_id.clone(),
                        session_id: session.session_id.parse().unwrap(),
                        attachment_generation: 1_u64.try_into().unwrap(),
                    },
                    hit: SearchHitRef {
                        history_id: session.history_id.clone(),
                        item_id: item.id.clone(),
                        place: item.order,
                        revision: IssuedPosition::from(item.order.get()),
                    },
                    matched_field: SearchMatchedField::UserMessage,
                    snippet: None,
                })
        })
        .collect();
    let reply = SearchResponse::Ok {
        body: SearchBody {
            result_id: v7_text(0x53, result_index)
                .parse::<SearchResultId>()
                .unwrap(),
            hits,
            next: SearchNext::Exhausted,
            truncated: false,
        },
    };
    serde_json::to_string(&reply).unwrap()
}

pub fn search_refused_reply() -> String {
    let reply = SearchResponse::Ending {
        ending: MachineReadEnding::Refused,
    };
    serde_json::to_string(&reply).unwrap()
}

/// Where a follow begins, as the fake Router answers its start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FollowFrom {
    After(u64),
    StartAgain(StartAgainReason),
}

/// The fake Router's answer to a follow's start. `restart_starts_again` is a
/// wrong build: after a restart, every position, saved or not, is refused.
pub fn follow_from(
    session: &FakeSession,
    start: &FollowStart,
    restarted: bool,
    restart_starts_again: bool,
) -> FollowFrom {
    if restarted && restart_starts_again {
        return FollowFrom::StartAgain(StartAgainReason::RunRestarted);
    }
    match start {
        FollowStart::AfterPage { history_id, as_of } if *history_id == session.history_id => {
            FollowFrom::After(as_of.get())
        }
        FollowStart::AfterPage { .. } => FollowFrom::StartAgain(StartAgainReason::HistoryReplaced),
        FollowStart::AfterPosition { position } => match (position, session.keeping) {
            (SessionPosition::SavedHistory { history_id, event }, SessionKeeping::Saved)
                if *history_id == session.history_id =>
            {
                FollowFrom::After(event.get())
            }
            (
                SessionPosition::InMemoryRun {
                    router_run_id,
                    event,
                },
                SessionKeeping::InMemory,
            ) if *router_run_id == session.run_id => FollowFrom::After(event.get()),
            (SessionPosition::InMemoryRun { .. }, _) => {
                FollowFrom::StartAgain(StartAgainReason::RunRestarted)
            }
            (SessionPosition::SavedHistory { .. }, _) => {
                FollowFrom::StartAgain(StartAgainReason::HistoryReplaced)
            }
        },
        FollowStart::BaselineAsOf { .. } => {
            FollowFrom::StartAgain(StartAgainReason::PositionUnknown)
        }
    }
}

fn ordinal(value: u64) -> FrameOrdinal {
    FrameOrdinal::try_from(value).unwrap()
}

/// A saved event's frame: `item`'s whole body at its event.
pub fn event_frame(ordinal_number: u64, session: &FakeSession, item: &Item) -> String {
    let frame = FollowFrame::Event {
        ordinal: ordinal(ordinal_number),
        position: session.position(item.order.get()),
        record: SessionEventRecord {
            format_version: 1,
            encoding: SessionEventEncoding::PlainJson,
            request_id: String::new(),
            payload: SessionEventPayload::Item {
                item: Box::new(item.clone()),
            },
        },
    };
    serde_json::to_string(&frame).unwrap()
}

/// Unsaved live text: the whole text so far of an open part.
pub fn open_text_frame(ordinal_number: u64, item_order: u64, text: &str) -> String {
    let frame = FollowFrame::OpenText {
        ordinal: ordinal(ordinal_number),
        item_id: format!("item-{item_order:04}").parse::<ItemId>().unwrap(),
        part_id: "part-1".parse::<PartId>().unwrap(),
        part_revision: 1,
        text: BoundedText::whole(text),
    };
    serde_json::to_string(&frame).unwrap()
}

/// Unsaved live text appended to an open part.
pub fn text_addition_frame(
    ordinal_number: u64,
    item_order: u64,
    from_byte: u32,
    text: &str,
) -> String {
    let frame = FollowFrame::TextAddition {
        ordinal: ordinal(ordinal_number),
        item_id: format!("item-{item_order:04}").parse::<ItemId>().unwrap(),
        part_id: "part-1".parse::<PartId>().unwrap(),
        part_revision: 1,
        from_byte,
        text: text.to_owned(),
    };
    serde_json::to_string(&frame).unwrap()
}

/// The follow's last frame.
pub fn end_frame(ordinal_number: u64, end: FollowEnd) -> String {
    let frame = FollowFrame::End {
        ordinal: ordinal(ordinal_number),
        end,
    };
    serde_json::to_string(&frame).unwrap()
}

/// A follow told to start again, for `reason`.
pub fn start_again_end(address: SessionReadAddress, reason: StartAgainReason) -> FollowEnd {
    FollowEnd::Ended {
        ending: AuthorizedSessionEnding::StartAgain { address, reason },
        last_position: None,
    }
}
