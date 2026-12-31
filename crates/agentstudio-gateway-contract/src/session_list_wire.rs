//! The session list the gateway answers from Central, never over the link
//! (R38, M18).
//!
//! Named stand-in: Central's live session list is `sessions/DEL-22`, not yet a
//! settled record (A24). Until it is, `ListedSession` is this repository's own
//! shape for one listed session, and Central's side is a fixture that serves
//! it. When DEL-22 lands, the gateway reads Central's published shape at a
//! pinned revision instead.

use crate::session_contract::EndpointRef;
use std::{borrow::Cow, fmt};

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};

/// Most bytes of a title filter.
pub const TITLE_FILTER_MAX_BYTES: usize = 256;

/// Words a session's title must contain: 1 to 256 UTF-8 bytes without NUL.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct TitleFilter(String);

impl TitleFilter {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for TitleFilter {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "TitleFilter({:?})", self.0)
    }
}

impl TryFrom<String> for TitleFilter {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.is_empty() || value.len() > TITLE_FILTER_MAX_BYTES || value.contains('\0') {
            return Err("a title filter is 1 to 256 UTF-8 bytes without NUL");
        }
        Ok(Self(value))
    }
}

impl From<TitleFilter> for String {
    fn from(value: TitleFilter) -> Self {
        value.0
    }
}

impl JsonSchema for TitleFilter {
    fn schema_name() -> Cow<'static, str> {
        "TitleFilter".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "minLength": 1,
            "maxLength": TITLE_FILTER_MAX_BYTES,
            "pattern": r"^[^\u0000]+$",
            "x-maxUtf8Bytes": TITLE_FILTER_MAX_BYTES
        })
    }
}

/// Local directory reads. Only membership verification needs a fresh, exhaustive walk.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DirectoryRead {
    Cached,
    AwaitInitial,
    Catchup,
    Membership,
}

/// The arguments of the `session_list` tool.
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionListArguments {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory_read: Option<DirectoryRead>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_filter: Option<TitleFilter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
}

/// One session Central lists: the Mac that holds it, its id there and its
/// title.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListedSession {
    pub machine_id: String,
    pub session_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registered_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_label: Option<String>,
    /// The EndpointRef this gateway serves the session under, not Central provenance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<EndpointRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
}

/// Older clients deny unknown list fields. Only send the directory to clients that request it.
pub const DIRECTORY_HEADER: &str = "agentstudio-session-directory";
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListedMachine {
    pub machine_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub endpoints: Vec<EndpointRef>,
    pub this_mac: bool,
    pub reachable: bool,
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListedWorkspace {
    /// Older directories identify the workspace only. A grant belongs to one Mac.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
    pub workspace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}
/// Central's list, as the gateway answers it.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionListReply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machines: Option<Vec<ListedMachine>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspaces: Option<Vec<ListedWorkspace>>,
    pub sessions: Vec<ListedSession>,
    /// More pages may exist beyond this refresh's deadline, cursor or page limit.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_filter_applied: Option<bool>,
}
