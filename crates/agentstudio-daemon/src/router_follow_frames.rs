//! A follow between the link and the Router (M10, R7, R12, R15).
//!
//! The link names where a follow starts by an event number alone; the Router
//! needs to know which history that number is in. The daemon keeps, per
//! connection and session, the last place it relayed: the history of the
//! newest page, or the position of the last saved event. A follow after a
//! page starts `afterPage` in that page's history; a follow after an event
//! starts `afterPosition` in that event's history or run, so a Router
//! restart with a saved history resumes and one with an in-memory run is
//! told to start again. With no known place, the follow starts again.
//!
//! Each Router frame is sorted, never opened further than its kind and
//! position: a saved event carries its event number; open text and text
//! additions are unsaved pieces; the end frame names how the follow ended.

use agentstudio_link_wire::{EventNumber, FollowEnd, SessionRef};
use serde::Deserialize;

use crate::router_call_shapes::{READ_CONTRACT_VERSION, read_address};

/// The most encoded bytes the Router may queue for the daemon on a follow
/// before cutting it off: the daemon's own live lane bound.
pub const ROUTER_FOLLOW_QUEUE_BYTES: u64 = 1024 * 1024;

/// The last place the daemon relayed for one connection's session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KnownPlace {
    /// The newest page relayed was read in this history.
    PageHistory { history_id: String },
    /// The last saved event relayed was in this saved history.
    SavedHistory { history_id: String },
    /// The last saved event relayed was in this in-memory run.
    InMemoryRun { router_run_id: String },
}

/// The Router's follow start for the link's `after`, or `None` when the
/// daemon knows no place to start from.
pub fn follow_start(known: Option<&KnownPlace>, after: EventNumber) -> Option<serde_json::Value> {
    let event = after.0.to_string();
    Some(match known? {
        KnownPlace::PageHistory { history_id } => serde_json::json!({
            "kind": "afterPage",
            "historyId": history_id,
            "asOf": event,
        }),
        KnownPlace::SavedHistory { history_id } => serde_json::json!({
            "kind": "afterPosition",
            "position": { "kind": "savedHistory", "historyId": history_id, "event": event },
        }),
        KnownPlace::InMemoryRun { router_run_id } => serde_json::json!({
            "kind": "afterPosition",
            "position": { "kind": "inMemoryRun", "routerRunId": router_run_id, "event": event },
        }),
    })
}

/// The Router's follow request for `session` from `start`.
pub fn follow_request(
    machine_id: &str,
    session: &SessionRef,
    start: serde_json::Value,
) -> serde_json::Value {
    serde_json::json!({
        "address": read_address(machine_id, session),
        "start": start,
        "maxBytes": ROUTER_FOLLOW_QUEUE_BYTES,
        "readVersion": READ_CONTRACT_VERSION,
    })
}

/// One Router follow frame, sorted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SortedFrame {
    Saved {
        event: EventNumber,
        place: KnownPlace,
    },
    Piece,
    End(FollowEnd),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FrameHead {
    kind: String,
    #[serde(default)]
    position: Option<PositionHead>,
    #[serde(default)]
    end: Option<EndHead>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PositionHead {
    kind: String,
    #[serde(default)]
    history_id: Option<String>,
    #[serde(default)]
    router_run_id: Option<String>,
    event: String,
}

#[derive(Deserialize)]
struct EndHead {
    kind: String,
    #[serde(default)]
    ending: Option<KindHead>,
}

#[derive(Deserialize)]
struct KindHead {
    kind: String,
}

/// Sorts one frame; `None` for a frame that is not the Router's.
pub fn sort_frame(frame: &str) -> Option<SortedFrame> {
    let head: FrameHead = serde_json::from_str(frame).ok()?;
    match head.kind.as_str() {
        "event" => {
            let position = head.position?;
            let event = EventNumber(position.event.parse().ok()?);
            let place = match position.kind.as_str() {
                "savedHistory" => KnownPlace::SavedHistory {
                    history_id: position.history_id?,
                },
                "inMemoryRun" => KnownPlace::InMemoryRun {
                    router_run_id: position.router_run_id?,
                },
                _ => return None,
            };
            Some(SortedFrame::Saved { event, place })
        }
        "waitingListChanged" | "openText" | "textAddition" | "baseline" => Some(SortedFrame::Piece),
        "end" => Some(SortedFrame::End(follow_end(&head.end?))),
        _ => None,
    }
}

/// How a Router follow ending reaches the link: refused is not admitted; a
/// reader cut off or a Router that cannot answer now continues; start again
/// starts again; success is over.
fn follow_end(end: &EndHead) -> FollowEnd {
    match end.kind.as_str() {
        "refused" => FollowEnd::NotAdmitted,
        _ => match end.ending.as_ref().map(|ending| ending.kind.as_str()) {
            Some("startAgain") => FollowEnd::StartAgain,
            Some("success") => FollowEnd::Stop,
            _ => FollowEnd::Continue,
        },
    }
}

/// How a follow that ended before it started (one JSON reply) reaches the
/// link: refused is not admitted; the machine-wide unavailable continues.
pub fn pre_target_end(reply: &str) -> FollowEnd {
    #[derive(Deserialize)]
    struct Reply {
        kind: String,
        #[serde(default)]
        ending: Option<KindHead>,
        #[serde(default)]
        end: Option<KindHead>,
    }
    let Ok(reply) = serde_json::from_str::<Reply>(reply) else {
        return FollowEnd::Stop;
    };
    let refused =
        |kind: &Option<KindHead>| kind.as_ref().is_some_and(|head| head.kind == "refused");
    if refused(&reply.ending) || refused(&reply.end) {
        FollowEnd::NotAdmitted
    } else if reply.kind == "preTargetEnding" {
        FollowEnd::Continue
    } else {
        FollowEnd::Stop
    }
}

#[cfg(test)]
#[path = "router_follow_frames_test.rs"]
mod tests;
