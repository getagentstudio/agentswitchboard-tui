//! Per-Router discovery. A failed call invalidates the catalog, never replaying a mutation.
use super::{
    MAX_UNARY_REPLY_BYTES, ROUTER_SESSION_PATH, ReaderSessionId, RouterCallError, RouterCredential,
    RouterHttpClient, ToolReply,
};
use bytes::Bytes;
use http_body_util::{BodyExt, Limited};
use hyper::{Request, header};
use serde::Deserialize;
use serde_json::Value;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Catalog {
    First,
    Second,
    Third,
}
#[derive(Deserialize)]
struct Listing {
    result: Tools,
}
#[derive(Deserialize)]
struct Tools {
    tools: Vec<NamedTool>,
}
#[derive(Deserialize)]
struct NamedTool {
    name: String,
}
pub(super) fn older() -> Result<ToolReply, RouterCallError> {
    serde_json::value::RawValue::from_string(r#"{"kind":"olderRouter"}"#.into())
        .map(ToolReply)
        .map_err(|_| RouterCallError::MalformedReply("invalid version ending"))
}
pub(super) fn unknown(body: &[u8]) -> bool {
    #[derive(Deserialize)]
    struct Failure {
        error: Reason,
    }
    #[derive(Deserialize)]
    struct Reason {
        message: String,
    }
    serde_json::from_slice::<Failure>(body)
        .is_ok_and(|r| matches!(r.error.message.as_str(), "tool not found" | "unknown tool"))
}
impl RouterHttpClient {
    async fn catalog(
        &self,
        credential: &RouterCredential,
        reader: &ReaderSessionId,
    ) -> Result<Catalog, RouterCallError> {
        let mut cache = self.catalog.lock().await;
        // Updating the Router restarts it and breaks open streams. That loss
        // invalidates this cache, so a live v1 connection needs no upgrade poll.
        if let Some(known) = *cache {
            return Ok(known);
        }
        let (response, _driver) = self
            .exchange(
                super::Priority::Front,
                Request::post(ROUTER_SESSION_PATH).header(header::CONTENT_TYPE, "application/json"),
                Bytes::from_static(
                    br#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#,
                ),
                credential,
                reader,
            )
            .await?;
        let bytes = Limited::new(response.into_body(), MAX_UNARY_REPLY_BYTES)
            .collect()
            .await
            .map_err(|_| RouterCallError::MalformedReply("broken tool list"))?
            .to_bytes();
        let list: Listing = serde_json::from_slice(&bytes)
            .map_err(|_| RouterCallError::MalformedReply("invalid tool list"))?;
        let version = if list
            .result
            .tools
            .iter()
            .any(|t| t.name == "session_account_options")
        {
            Catalog::Third
        } else if list
            .result
            .tools
            .iter()
            .any(|t| t.name == "session_capabilities")
        {
            Catalog::Second
        } else {
            Catalog::First
        };
        *cache = Some(version);
        Ok(version)
    }
    pub(super) async fn prepare(
        &self,
        name: &str,
        arguments: &Value,
        credential: &RouterCredential,
        reader: &ReaderSessionId,
    ) -> Result<Option<Value>, RouterCallError> {
        let mut request = arguments.clone();
        if arguments.get("readVersion").is_none() {
            return Ok(Some(request));
        }
        let version = self.catalog(credential, reader).await?;
        let ceiling = match version {
            Catalog::First => 1,
            Catalog::Second => 2,
            Catalog::Third => 3,
        };
        let effective = arguments
            .get("readVersion")
            .and_then(Value::as_u64)
            .unwrap_or(1)
            .min(ceiling);
        if effective < 3 && matches!(name, "session_account_options" | "session_account_switch") {
            return Ok(None);
        }
        if let Some(v) = request.get_mut("readVersion") {
            *v = effective.into();
        }
        if effective == 1
            && (matches!(
                name,
                "session_capabilities"
                    | "session_start_options"
                    | "session_settings_change"
                    | "session_files_find"
            ) || arguments.pointer("/action/kind").and_then(Value::as_str)
                == Some("compactSession")
                || arguments.pointer("/verb/kind").and_then(Value::as_str) == Some("attachment")
                || arguments.get("attachments").is_some()
                || arguments
                    .pointer("/action/parts")
                    .and_then(Value::as_array)
                    .is_some_and(|parts| {
                        parts.iter().any(|part| part.get("attachmentId").is_some())
                    }))
        {
            return Ok(None);
        }
        Ok(Some(request))
    }
}
