//! Turning a link `RouterCall` into the Router's own read request, and the
//! Router's reply back into what the link carries (M10, R2, R5).
//!
//! The daemon supplies what it owns: the address (its machine, the session
//! the link admitted, the attachment generation the link named) or, for a
//! search, its machine id; the read-contract version; and a byte budget that
//! fits one page room. The completed request is decoded into the Router's
//! published request type at the pinned revision, so a malformed one is
//! refused here and never reaches the Router.
//!
//! A reply's items each become one page item, as the Router's exact bytes;
//! the rest of the reply becomes the answered ending. The Router's one
//! refusal becomes the link's not-admitted refusal, with nothing added.

use std::collections::BTreeMap;

use agentstudio_link_quiche::SourcePage;
use agentstudio_link_wire::wire_limits::MAX_ROUTER_FRAME_BYTES;
use agentstudio_link_wire::{
    PageEnd, PageFailureReason, PageRefusalReason, RouterCallArguments, RouterFrame,
    RouterReadTool, RouterReply, SessionRef,
};
use serde::Deserialize;
use serde_json::value::RawValue;
use switchboard_session_calls::{
    InspectRequest, PageRequest, SearchRequest, WaitingApprovalsRequest,
};

use crate::router_http_client::RouterReadTool as HttpTool;

/// The read-contract version the daemon reads: version three before link and catalog negotiation.
pub const READ_CONTRACT_VERSION: u32 = switchboard_session_calls::ReadContractVersion::V3.get();
/// The most encoded bytes the daemon lets one page reply take: a page room
/// less room for every item's slot and the ending (R14, R16: a 384 KiB item
/// still fits).
pub const ROUTER_PAGE_REPLY_BYTES: u64 = 480 * 1024;

/// Why a link request is not a Router call the daemon makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CallRefusal {
    #[error("the arguments are not a JSON object")]
    NotAnObject,
    #[error("the arguments name a field the daemon owns")]
    OwnedField,
    #[error("the completed request is not the Router's request")]
    NotTheRoutersRequest,
}

/// The HTTP tool a link tool calls.
pub fn http_tool(tool: RouterReadTool) -> HttpTool {
    match tool {
        RouterReadTool::AccountOptions => HttpTool::AccountOptions,
        RouterReadTool::Page => HttpTool::Page,
        RouterReadTool::Capabilities => HttpTool::Capabilities,
        RouterReadTool::StartOptions => HttpTool::StartOptions,
        RouterReadTool::FilesFind => HttpTool::FilesFind,
        RouterReadTool::Search => HttpTool::Search,
        RouterReadTool::Inspect => HttpTool::Inspect,
        RouterReadTool::WaitingApprovals => HttpTool::WaitingApprovals,
    }
}

/// The address JSON the daemon supplies for `session` on `machine_id`.
pub fn read_address(machine_id: &str, session: &SessionRef) -> serde_json::Value {
    serde_json::json!({
        "machineId": machine_id,
        "sessionId": session.session_id,
        "attachmentGeneration": session.history,
    })
}

/// Completes the link's arguments into the Router's request for `tool`.
pub fn router_request(
    tool: RouterReadTool,
    arguments: &RouterCallArguments,
    machine_id: &str,
    session: &SessionRef,
) -> Result<serde_json::Value, CallRefusal> {
    router_request_for(tool, arguments, machine_id, Some(session))
}
pub(crate) fn router_request_for(
    tool: RouterReadTool,
    arguments: &RouterCallArguments,
    machine_id: &str,
    session: Option<&SessionRef>,
) -> Result<serde_json::Value, CallRefusal> {
    let mut object: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(arguments.as_bytes()).map_err(|_| CallRefusal::NotAnObject)?;
    for owned in ["address", "machineId", "readVersion"] {
        if object.contains_key(owned) {
            return Err(CallRefusal::OwnedField);
        }
    }
    match tool {
        RouterReadTool::Search => {
            object.insert("machineId".into(), machine_id.into());
        }
        RouterReadTool::StartOptions => {}
        RouterReadTool::Capabilities
        | RouterReadTool::AccountOptions
        | RouterReadTool::FilesFind
        | RouterReadTool::Page
        | RouterReadTool::Inspect
        | RouterReadTool::WaitingApprovals => {
            object.insert(
                "address".into(),
                read_address(
                    machine_id,
                    session.ok_or(CallRefusal::NotTheRoutersRequest)?,
                ),
            );
        }
    }
    object.insert("readVersion".into(), READ_CONTRACT_VERSION.into());
    if tool == RouterReadTool::Page {
        let asked = object
            .get("maxBytes")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(ROUTER_PAGE_REPLY_BYTES);
        object.insert("maxBytes".into(), asked.min(ROUTER_PAGE_REPLY_BYTES).into());
    }
    let request = serde_json::Value::Object(object);
    use switchboard_session_calls::session_client as client;
    let typed = match tool {
        RouterReadTool::AccountOptions => serde_json::from_value::<
            switchboard_session_calls::session_account::SessionAccountOptionsRequest,
        >(request.clone())
        .is_ok(),
        RouterReadTool::Capabilities => {
            serde_json::from_value::<client::CapabilitiesRequest>(request.clone()).is_ok()
        }
        RouterReadTool::FilesFind => {
            serde_json::from_value::<client::FilesFindRequest>(request.clone()).is_ok()
        }
        RouterReadTool::StartOptions => {
            serde_json::from_value::<client::StartOptionsRequest>(request.clone()).is_ok()
        }
        RouterReadTool::Page => serde_json::from_value::<PageRequest>(request.clone()).is_ok(),
        RouterReadTool::Search => serde_json::from_value::<SearchRequest>(request.clone()).is_ok(),
        RouterReadTool::Inspect => {
            serde_json::from_value::<InspectRequest>(request.clone()).is_ok()
        }
        RouterReadTool::WaitingApprovals => {
            serde_json::from_value::<WaitingApprovalsRequest>(request.clone()).is_ok()
        }
    };
    typed
        .then_some(request)
        .ok_or(CallRefusal::NotTheRoutersRequest)
}

/// One JSON object's fields, each as the Router's bytes.
type RawFields = BTreeMap<String, Box<RawValue>>;

/// The `kind` an ending or reply names, if it names one.
fn kind_of(raw: &RawValue) -> Option<String> {
    #[derive(Deserialize)]
    struct Kind {
        kind: String,
    }
    serde_json::from_str::<Kind>(raw.get())
        .ok()
        .map(|kind| kind.kind)
}

/// The link's answer for a Router reply (its structured content).
pub fn link_answer(reply: &str) -> SourcePage {
    let failed = |reason| SourcePage::ending(PageEnd::Failed { reason });
    let Ok(mut fields) = serde_json::from_str::<RawFields>(reply) else {
        return failed(PageFailureReason::BadFrame);
    };
    let Some(kind) = fields
        .get("kind")
        .and_then(|kind| serde_json::from_str::<String>(kind.get()).ok())
    else {
        return failed(PageFailureReason::BadFrame);
    };
    let refused = matches!(kind.as_str(), "ending" | "preTargetEnding")
        && fields
            .get("ending")
            .and_then(|ending| kind_of(ending))
            .is_some_and(|ending| ending == "refused");
    if refused {
        // The Router's one refusal: the link says only "not admitted".
        return SourcePage::ending(PageEnd::Refused {
            reason: PageRefusalReason::NotAdmitted,
        });
    }
    let mut body = match fields.remove("body") {
        Some(body) => match serde_json::from_str::<RawFields>(body.get()) {
            Ok(body) => Some(body),
            Err(_) => return failed(PageFailureReason::BadFrame),
        },
        None => None,
    };
    let items = match body.as_mut().and_then(|body| body.remove("items")) {
        Some(items) => match serde_json::from_str::<Vec<Box<RawValue>>>(items.get()) {
            Ok(items) => items,
            Err(_) => return failed(PageFailureReason::BadFrame),
        },
        None => Vec::new(),
    };
    let mut frames = Vec::with_capacity(items.len());
    for item in items {
        match RouterFrame::new(item.get().as_bytes().to_vec()) {
            Ok(frame) => frames.push(frame),
            Err(_) => return failed(PageFailureReason::BadFrame),
        }
    }
    let Some(reply) = encoded_reply(fields, body) else {
        return failed(PageFailureReason::BadFrame);
    };
    let item_count = u32::try_from(frames.len()).unwrap_or(u32::MAX);
    SourcePage {
        items: frames,
        end: PageEnd::Answered {
            item_count,
            reply: Box::new(reply),
        },
        raw_bytes_follow: false,
    }
}

/// The reply without its items: every other field as the Router's bytes.
fn encoded_reply(mut reply: RawFields, body: Option<RawFields>) -> Option<RouterReply> {
    if let Some(body) = body {
        let body = serde_json::to_string(&body).ok()?;
        reply.insert("body".into(), RawValue::from_string(body).ok()?);
    }
    let bytes = serde_json::to_vec(&reply).ok()?;
    (bytes.len() <= MAX_ROUTER_FRAME_BYTES)
        .then_some(bytes)
        .and_then(RouterReply::new)
}

#[cfg(test)]
#[path = "router_call_shapes_test.rs"]
mod tests;
