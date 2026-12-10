//! Inspect and search as the Router calls the link carries (M10, R2), and the Router's answer
//! back as the gateway's inspect result and search hits.
//!
//! Both calls' arguments are the Router's own request without what the daemon owns (the
//! address or machine id, and the read version); the answer is checked with the Router's own
//! reply types at the pinned revision before anything is taken from it. A Router search names
//! every session it found on its machine; only hits in a session this gateway may read, on the
//! endpoint asked about, are kept. The Router measures no depth below the newest message and
//! no cut for a hit, so neither is made up here.

use agentstudio_gateway_contract::{
    session_contract::{HistoryAvailability, InspectResult, SessionReadiness, SessionRef},
    session_read_wire::{
        DecimalPosition, SearchHit, SearchHitRef, SearchMatchedField, SearchWords,
    },
};
use agentstudio_link_wire::{
    CheckedPage, PageEnd, PageQuery, RouterCallArguments, RouterReadTool,
    SessionRef as LinkSessionRef,
};
use switchboard_session_calls as router;

use crate::session::session_source::{SessionSourceError, SourceReadError, SourceSearchResult};

/// The link query for an inspect: the Router's inspect call, whose every field the daemon owns.
pub fn inspect_query() -> Result<PageQuery, SessionSourceError> {
    let arguments =
        RouterCallArguments::new(b"{}".to_vec()).ok_or(SessionSourceError::Unavailable)?;
    Ok(PageQuery::RouterCall {
        tool: RouterReadTool::Inspect,
        arguments,
    })
}

/// The link query for a search of `words`, at most `limit` hits.
pub fn search_query(words: &SearchWords, limit: u32) -> Result<PageQuery, SessionSourceError> {
    let unavailable = |_| SessionSourceError::Unavailable;
    let selector = router::SearchSelector::Words {
        words: router::SearchWords::try_from(words.as_str().to_owned()).map_err(unavailable)?,
    };
    let call = serde_json::json!({
        "selector": serde_json::to_value(selector).map_err(|_| SessionSourceError::Unavailable)?,
        "limit": std::num::NonZeroU32::new(limit).ok_or(SessionSourceError::Unavailable)?,
    });
    let bytes = serde_json::to_vec(&call).map_err(|_| SessionSourceError::Unavailable)?;
    let arguments = RouterCallArguments::new(bytes).ok_or(SessionSourceError::Unavailable)?;
    Ok(PageQuery::RouterCall {
        tool: RouterReadTool::Search,
        arguments,
    })
}

/// The Router's reply a call answered with no items, as its bytes. A reply that carried items
/// is not an inspect's or a search's.
fn answered_reply(page: &CheckedPage) -> Option<&[u8]> {
    match &page.end {
        PageEnd::Answered {
            item_count: 0,
            reply,
        } if page.items.is_empty() => Some(reply.as_bytes()),
        _ => None,
    }
}

/// The gateway's inspect result for `target` from the Router's inspect reply.
pub fn inspect_outcome(
    target: SessionRef,
    page: &CheckedPage,
) -> Result<InspectResult, SessionSourceError> {
    let reply = answered_reply(page).ok_or(SessionSourceError::Unavailable)?;
    let response: router::InspectResponse =
        serde_json::from_slice(reply).map_err(|_| SessionSourceError::Unavailable)?;
    match response {
        router::SessionCallResponse::Ok { body, .. } => Ok(InspectResult {
            target,
            readiness: readiness(body.readiness),
            history: HistoryAvailability::Available,
        }),
        // A refusal says nothing about the session (R2): not there and not allowed read alike.
        router::SessionCallResponse::Ending {
            ending: router::SessionReadEnding::Refused,
        }
        | router::SessionCallResponse::PreTargetEnding {
            ending: router::MachineReadEnding::Refused,
        } => Err(SessionSourceError::Denied),
        router::SessionCallResponse::TargetError { .. }
        | router::SessionCallResponse::Ending { .. }
        | router::SessionCallResponse::PreTargetEnding { .. } => {
            Err(SessionSourceError::Unavailable)
        }
    }
}

fn readiness(readiness: router::SessionReadiness) -> SessionReadiness {
    match readiness {
        router::SessionReadiness::Live {
            history_id,
            saved_head,
            router_run_id,
        } => SessionReadiness::Live {
            history_id: history_id.to_string(),
            saved_head: DecimalPosition(saved_head.get()),
            router_run_id: router_run_id.to_string(),
        },
        router::SessionReadiness::SavedNotLoaded {
            history_id,
            saved_head,
        } => SessionReadiness::SavedNotLoaded {
            history_id: history_id.to_string(),
            saved_head: DecimalPosition(saved_head.get()),
        },
    }
}

/// The gateway's hits from the Router's search reply: each hit in one of the `readable`
/// sessions becomes a hit on that session's gateway target; every other hit is dropped.
pub fn search_outcome(
    page: &CheckedPage,
    readable: &[(SessionRef, LinkSessionRef)],
) -> Result<SourceSearchResult, SourceReadError> {
    let unavailable = || SourceReadError::from(SessionSourceError::Unavailable);
    let reply = answered_reply(page).ok_or_else(unavailable)?;
    let response: router::SearchResponse =
        serde_json::from_slice(reply).map_err(|_| unavailable())?;
    let body = match response {
        router::SearchResponse::Ok { body } => body,
        router::SearchResponse::Ending {
            ending: router::MachineReadEnding::Refused,
        } => return Err(SessionSourceError::Denied.into()),
        router::SearchResponse::Ending { .. } => return Err(unavailable()),
    };
    let hits = body
        .hits
        .into_iter()
        .filter_map(|hit| {
            let session_id = hit.address.session_id.to_string();
            let (target, _) = readable
                .iter()
                .find(|(_, link)| link.session_id == session_id)?;
            Some(gateway_hit(target.clone(), hit))
        })
        .collect();
    Ok(SourceSearchResult {
        hits,
        // More matched than this page holds, whether the Router capped its result set or holds
        // further pages of it.
        truncated: body.truncated || matches!(body.next, router::SearchNext::More { .. }),
    })
}

fn gateway_hit(target: SessionRef, hit: router::SearchHit) -> SearchHit {
    SearchHit {
        target,
        hit: SearchHitRef {
            history_id: hit.hit.history_id.to_string(),
            item_id: hit.hit.item_id.as_str().to_owned(),
            place: DecimalPosition(hit.hit.place.get()),
            revision: DecimalPosition(hit.hit.revision.get()),
        },
        matched_field: match hit.matched_field {
            router::SearchMatchedField::UserMessage => SearchMatchedField::UserMessage,
            router::SearchMatchedField::AssistantText => SearchMatchedField::AssistantText,
            router::SearchMatchedField::ToolRequest => SearchMatchedField::ToolRequest,
        },
        snippet: hit.snippet.map(|snippet| snippet.text().to_owned()),
        depth_at_cut: None,
        cut: None,
    }
}

#[cfg(test)]
#[path = "link_inspect_search_test.rs"]
pub(crate) mod tests;
