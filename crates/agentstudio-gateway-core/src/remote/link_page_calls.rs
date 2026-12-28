//! A gateway page read as the Router page call the link carries, and the link's answer back
//! as the gateway's page outcome (M10, R2, R5, R16).
//!
//! The call's arguments are the Router's own page request without the address and read
//! version, which the daemon owns; the selector is built from the Router's published types,
//! so its JSON is the Router's. The answer is checked with the Router's own reply types at
//! the pinned revision before anything is taken from it, and each item stays the Router's
//! exact bytes.

use std::collections::BTreeMap;

use agentstudio_gateway_contract::{
    observation_records::RawRouterItem,
    session_read_wire::{DecimalPosition, HitMatch, PageEdge, SessionPosition, StartAgainReason},
};
use agentstudio_link_wire::{
    CheckedPage, PageEnd, PageQuery, PageRefusalReason, RouterCallArguments, RouterFrame,
    RouterReadTool,
};
use serde_json::value::RawValue;
use switchboard_session_calls as router;
use switchboard_session_payloads::{ItemId, ItemOrder};
use workspace_ids::{HistoryId, PinId};

use crate::session::session_source::{
    SessionSourceError, SourcePage, SourcePageOutcome, SourcePageRequest, SourcePageSelector,
    SourceReadError,
};

/// Why a gateway page read cannot be carried as a Router page call. Nothing is asked of the
/// link for such a read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PageCallRefusal {
    #[error("the read names a pin, history or item the Router never issues")]
    NotARouterName,
    #[error("the read asks for no items or no bytes")]
    EmptyBudget,
    #[error("the call's arguments do not fit the link's argument limit")]
    ArgumentsTooLarge,
}

/// The link query for one page read: the Router page call with its selector, item limit and
/// byte budget.
pub fn page_query(request: &SourcePageRequest) -> Result<PageQuery, PageCallRefusal> {
    if request.item_limit == 0 || request.max_bytes == 0 {
        return Err(PageCallRefusal::EmptyBudget);
    }
    let selector = serde_json::to_value(router_selector(&request.selector)?)
        .map_err(|_| PageCallRefusal::NotARouterName)?;
    let mut call = serde_json::Map::new();
    call.insert("selector".into(), selector);
    call.insert("limit".into(), request.item_limit.into());
    call.insert("maxBytes".into(), request.max_bytes.into());
    let bytes = serde_json::to_vec(&call).map_err(|_| PageCallRefusal::NotARouterName)?;
    let arguments = RouterCallArguments::new(bytes).ok_or(PageCallRefusal::ArgumentsTooLarge)?;
    Ok(PageQuery::RouterCall {
        tool: RouterReadTool::Page,
        arguments,
    })
}

fn router_selector(selector: &SourcePageSelector) -> Result<router::PageSelector, PageCallRefusal> {
    let not_a_name = |_| PageCallRefusal::NotARouterName;
    Ok(match selector {
        SourcePageSelector::Newest => router::PageSelector::Newest,
        SourcePageSelector::OlderThan { pin_id, before } => router::PageSelector::OlderThan {
            pin_id: pin_id.parse::<PinId>().map_err(not_a_name)?,
            before: ItemOrder::from(before.0),
        },
        SourcePageSelector::Around { hit } => router::PageSelector::Around {
            target: router::SearchHitRef {
                history_id: hit.history_id.parse::<HistoryId>().map_err(not_a_name)?,
                item_id: hit
                    .item_id
                    .parse::<ItemId>()
                    .map_err(|_| PageCallRefusal::NotARouterName)?,
                place: ItemOrder::from(hit.place.0),
                revision: router::IssuedPosition::from(hit.revision.0),
            },
        },
    })
}

/// The gateway's outcome for a page the link handed on whole.
pub fn page_outcome(page: CheckedPage) -> Result<SourcePageOutcome, SourceReadError> {
    page_with_queue(page, &mut QueueCut::default())
}

#[derive(Default)]
pub(super) struct QueueCut {
    pub open_turn_id: Option<String>,
    pub entries: Vec<router::WaitingPromptSummary>,
    pub unreadable: Option<std::num::NonZeroU32>,
}
pub(super) fn page_with_queue(
    page: CheckedPage,
    queue: &mut QueueCut,
) -> Result<SourcePageOutcome, SourceReadError> {
    let CheckedPage { items, end } = page;
    match end {
        // Every item the Router's reply held arrived, or none of it is shown.
        PageEnd::Answered { item_count, .. }
            if usize::try_from(item_count).ok() != Some(items.len()) =>
        {
            Err(unavailable())
        }
        PageEnd::Answered { reply, .. } => answered_page(&items, reply.as_bytes(), queue),
        other => Err(page_ending(other)),
    }
}

/// How a page read ended when the link carried no Router answer for it. A refusal says
/// nothing about the session (R2): a reader not admitted and a session the daemon does not
/// hold are both denied.
pub fn page_ending(end: PageEnd) -> SourceReadError {
    match end {
        PageEnd::Failed {
            reason: agentstudio_link_wire::PageFailureReason::RouterUnreachable,
        } => SessionSourceError::RouterUnreachable.into(),
        PageEnd::Cancelled => SourceReadError::Cancelled,
        PageEnd::Refused {
            reason: PageRefusalReason::NotAdmitted | PageRefusalReason::UnknownSession,
        } => SessionSourceError::Denied.into(),
        PageEnd::Refused {
            reason:
                PageRefusalReason::BadRequest
                | PageRefusalReason::TicketRequired
                | PageRefusalReason::IdentityNotCurrent,
        }
        | PageEnd::Expired
        | PageEnd::Failed { .. }
        | PageEnd::Whole { .. }
        | PageEnd::Answered { .. } => SessionSourceError::Unavailable.into(),
    }
}

fn unavailable() -> SourceReadError {
    SessionSourceError::Unavailable.into()
}

/// The Router's page reply with its items put back where the Router wrote them, checked
/// with the Router's own types, then mapped.
fn answered_page(
    items: &[RouterFrame],
    reply: &[u8],
    queue: &mut QueueCut,
) -> Result<SourcePageOutcome, SourceReadError> {
    let raw_items = items
        .iter()
        .map(|frame| {
            let text = std::str::from_utf8(frame.as_bytes()).ok()?;
            RawValue::from_string(text.to_owned()).ok()
        })
        .collect::<Option<Vec<Box<RawValue>>>>()
        .ok_or_else(unavailable)?;
    let reply = std::str::from_utf8(reply).map_err(|_| unavailable())?;
    let whole = reply_with_items(reply, &raw_items).ok_or_else(unavailable)?;
    let response: router::PageResponse = serde_json::from_str(&whole).map_err(|_| unavailable())?;
    match response {
        router::SessionCallResponse::Ok {
            body,
            waiting_prompts,
            unreadable_waiting,
            ..
        } => {
            *queue = QueueCut {
                open_turn_id: body.open_turn_id.map(Into::into),
                entries: waiting_prompts,
                unreadable: unreadable_waiting,
            };
            Ok(SourcePageOutcome::Page(SourcePage {
                pin_id: body.pin_id.to_string(),
                // A page is always read in a saved history: the Router names it.
                as_of: SessionPosition::SavedHistory {
                    history_id: body.history_id.to_string(),
                    event: DecimalPosition(body.as_of.get()),
                },
                items: raw_items.into_iter().map(RawRouterItem::from_raw).collect(),
                older: page_edge(body.older),
                newer: page_edge(body.newer),
                hit: body.hit.map(|hit| match hit {
                    router::HitMatch::Unchanged => HitMatch::Unchanged,
                    router::HitMatch::Changed => HitMatch::Changed,
                }),
            }))
        }
        router::SessionCallResponse::TargetError { error, .. } => Ok(match error {
            router::SessionTargetError::ItemTooLarge { needed_bytes } => {
                SourcePageOutcome::ItemTooLarge {
                    needed_bytes: u64::from(needed_bytes.get()),
                }
            }
            router::SessionTargetError::HitExpired => SourcePageOutcome::HitExpired,
        }),
        router::SessionCallResponse::Ending { ending } => match ending {
            router::SessionReadEnding::Refused => Err(SessionSourceError::Denied.into()),
            router::SessionReadEnding::Authorized { ending } => match ending {
                router::AuthorizedSessionEnding::StartAgain { reason, .. } => {
                    Ok(SourcePageOutcome::StartAgain(start_again_reason(reason)))
                }
                router::AuthorizedSessionEnding::Success { .. }
                | router::AuthorizedSessionEnding::Unavailable { .. }
                | router::AuthorizedSessionEnding::CancelledOrTimedOut { .. } => Err(unavailable()),
            },
        },
        router::SessionCallResponse::PreTargetEnding { ending } => match ending {
            router::MachineReadEnding::Refused => Err(SessionSourceError::Denied.into()),
            router::MachineReadEnding::Success
            | router::MachineReadEnding::Unavailable { .. }
            | router::MachineReadEnding::CancelledOrTimedOut { .. } => Err(unavailable()),
        },
    }
}

/// One JSON object's fields, each as the Router's bytes.
type RawFields = BTreeMap<String, Box<RawValue>>;

/// The reply text with `items` back in its body. A reply without a body carries no items.
fn reply_with_items(reply: &str, items: &[Box<RawValue>]) -> Option<String> {
    let mut fields: RawFields = serde_json::from_str(reply).ok()?;
    let Some(body) = fields.remove("body") else {
        return items.is_empty().then(|| reply.to_owned());
    };
    let mut body: RawFields = serde_json::from_str(body.get()).ok()?;
    if body.contains_key("items") {
        // The daemon takes the items out; a reply that still has them is not its.
        return None;
    }
    let joined = items
        .iter()
        .map(|item| item.get())
        .collect::<Vec<_>>()
        .join(",");
    body.insert(
        "items".into(),
        RawValue::from_string(format!("[{joined}]")).ok()?,
    );
    let body = RawValue::from_string(serde_json::to_string(&body).ok()?).ok()?;
    fields.insert("body".into(), body);
    serde_json::to_string(&fields).ok()
}

fn page_edge(edge: router::PageEdge) -> PageEdge {
    match edge {
        router::PageEdge::Exhausted => PageEdge::Exhausted,
        router::PageEdge::More { from } => PageEdge::More {
            from: DecimalPosition(from.get()),
        },
    }
}

/// The Router's reason, unchanged in name.
pub fn start_again_reason(reason: router::StartAgainReason) -> StartAgainReason {
    match reason {
        router::StartAgainReason::PinExpired => StartAgainReason::PinExpired,
        router::StartAgainReason::HistoryReplaced => StartAgainReason::HistoryReplaced,
        router::StartAgainReason::RunRestarted => StartAgainReason::RunRestarted,
        router::StartAgainReason::AttachmentChanged => StartAgainReason::AttachmentChanged,
        router::StartAgainReason::PositionUnknown => StartAgainReason::PositionUnknown,
    }
}

#[cfg(test)]
#[path = "link_page_calls_test.rs"]
pub(crate) mod tests;
