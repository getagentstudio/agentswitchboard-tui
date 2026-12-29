use agentstudio_gateway_contract::{
    observation_records::{OrderedRecord, RawRouterItem, TranscriptEvent},
    session_contract::SessionRef,
    session_read_wire::{AssembledPage, ReadPageReply},
};
use agstui_driving_core::BackendError;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, value::RawValue};
pub(crate) fn transport(error: impl ToString) -> BackendError {
    BackendError::Transport {
        message: error.to_string(),
    }
}

// Gateway response structs are Serialize-only. Decode their envelope here,
// retaining raw structuredContent so router items keep their original bytes.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    jsonrpc: String,
    id: String,
    result: ToolResult,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ToolResult {
    content: [Content; 1],
    structured_content: Box<RawValue>,
    is_error: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Content {
    r#type: String,
    text: String,
}

pub(crate) const CENTRAL_UNREACHABLE: &str = "Central could not be reached";
fn central_unavailable(value: &Value) -> bool {
    matches!(
        value.get("message").and_then(Value::as_str),
        Some(CENTRAL_UNREACHABLE | "Central unavailable" | "Central unreachable")
    ) || value.get("reason").and_then(Value::as_str) == Some("centralUnavailable")
}
pub(crate) const ROUTER_UNREACHABLE: &str = "Router unreachable";

pub(crate) fn decode_result<R: DeserializeOwned>(wire: &[u8], id: &str) -> Result<R, BackendError> {
    let (error, raw) = checked_content(wire, id)?;
    if error {
        let failure = serde_json::from_str::<Value>(raw.get()).map_err(transport)?;
        return Err(transport(
            match failure.get("kind").and_then(Value::as_str) {
                Some("notFound") => "session not found",
                Some("unavailable")
                    if failure.get("message").and_then(Value::as_str)
                        == Some(ROUTER_UNREACHABLE) =>
                {
                    ROUTER_UNREACHABLE
                }
                Some("unavailable") if central_unavailable(&failure) => CENTRAL_UNREACHABLE,
                Some("unavailable")
                    if failure.get("message").and_then(Value::as_str) == Some("login-required") =>
                {
                    "login-required"
                }
                Some("unavailable") => "session unavailable",
                _ => "gateway refused the request",
            },
        ));
    }
    serde_json::from_str(raw.get()).map_err(transport)
}

/// The gateway can report a missing session before a Router reply exists.
/// Keep those replies distinct from a timeout, broken relay or invalid body.
pub(crate) fn capability_reply(
    wire: &[u8],
    id: &str,
) -> Result<Result<Value, String>, BackendError> {
    let (error, raw) = checked_content(wire, id)?;
    let value: Value = serde_json::from_str(raw.get()).map_err(transport)?;
    if !error {
        return Ok(Ok(value));
    }
    if value.get("mcpResult").and_then(Value::as_str) == Some("error") {
        match value.get("kind").and_then(Value::as_str) {
            Some("notFound") => return Ok(Err("refused".into())),
            Some("unavailable")
                if value.get("message").and_then(Value::as_str) == Some(ROUTER_UNREACHABLE) =>
            {
                return Err(transport(ROUTER_UNREACHABLE));
            }
            Some("unavailable") if central_unavailable(&value) => {
                return Err(transport(CENTRAL_UNREACHABLE));
            }
            Some("unavailable") => return Ok(Err("unavailable".into())),
            _ => {}
        }
    }
    Err(transport("gateway refused the request"))
}

fn checked_content(wire: &[u8], id: &str) -> Result<(bool, Box<RawValue>), BackendError> {
    let env: Envelope = serde_json::from_slice(wire).map_err(transport)?;
    let [content] = env.result.content;
    let raw = env.result.structured_content.get();
    if env.jsonrpc != "2.0"
        || env.id != id
        || content.r#type != "text"
        || serde_json::from_str::<Value>(&content.text).map_err(transport)?
            != serde_json::from_str::<Value>(raw).map_err(transport)?
    {
        return Err(transport(
            "gateway refused or returned divergent MCP content",
        ));
    }
    Ok((env.result.is_error, env.result.structured_content))
}

// Internally tagged Serde enums buffer their payload before dispatching.
// Read RawValue-bearing variants directly from the original JSON instead.
#[derive(Deserialize)]
struct Tag {
    kind: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    kind: String,
    target: SessionRef,
    page: AssembledPage,
}
pub(crate) fn decode_page(raw: &RawValue) -> Result<ReadPageReply, BackendError> {
    if serde_json::from_str::<Tag>(raw.get())
        .map_err(transport)?
        .kind
        == "ok"
    {
        let page: Page = serde_json::from_str(raw.get()).map_err(transport)?;
        if page.kind != "ok" {
            return Err(transport("invalid page tag"));
        }
        return Ok(ReadPageReply::Ok {
            target: page.target,
            page: page.page,
        });
    }
    serde_json::from_str(raw.get()).map_err(transport)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WireRecord {
    sequence: u64,
    event: Box<RawValue>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ItemEvent {
    #[serde(rename = "kind")]
    _kind: String,
    item: RawRouterItem,
}

impl WireRecord {
    pub fn decode(self) -> Result<OrderedRecord, BackendError> {
        let text = self.event.get();
        let event = if serde_json::from_str::<Tag>(text).map_err(transport)?.kind == "sessionItem" {
            TranscriptEvent::SessionItem {
                item: serde_json::from_str::<ItemEvent>(text)
                    .map_err(transport)?
                    .item,
            }
        } else {
            serde_json::from_str(text).map_err(transport)?
        };
        Ok(OrderedRecord {
            sequence: self.sequence,
            event,
        })
    }
}
#[cfg(test)]
#[path = "gateway_envelope_test.rs"]
mod tests;
