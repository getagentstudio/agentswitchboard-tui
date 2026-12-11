//! The effect-free search plugin's typed RPC calls and events (`M13`, `R37`). The plugin
//! searches, reads a hit's context and asks to open a hit in the transcript; the shim answers
//! from the Gateway and stays the only owner of turning Router items into transcript rows.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::session_read_wire::{
    DecimalPosition, HitMatch, SearchHitRef, SearchMatchedField, SessionPosition,
};

/// One search as the user typed it. Each new query carries a larger `generation`; the shim
/// cancels the older search and answers it as superseded.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginSearchRequest {
    pub session_id: String,
    pub generation: u64,
    pub words: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginSearchHit {
    /// The session the hit belongs to, which may differ from the session the search was
    /// asked from (a search over the link spans every readable session); its context and its
    /// open are asked for in this session.
    pub session_id: String,
    pub hit: SearchHitRef,
    pub matched_field: SearchMatchedField,
    /// Empty when the source sent no snippet for this hit.
    pub snippet: String,
    /// How deep the hit's message sat at `cut`; 1 is the newest. Absent when the source
    /// measured no depth (a Router search over the link).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth_at_cut: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cut: Option<SessionPosition>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum PluginSearchOutcome {
    Hits {
        hits: Vec<PluginSearchHit>,
        truncated: bool,
    },
    /// A newer search replaced this one; its results are never shown.
    Superseded,
    Failed {
        reason: String,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginSearchResponse {
    pub generation: u64,
    pub outcome: PluginSearchOutcome,
}

/// Read the whole messages around one hit for the plugin's own page.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginHitContextRequest {
    pub session_id: String,
    pub hit: SearchHitRef,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PluginContextRole {
    User,
    Assistant,
    Notice,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginContextRow {
    pub message_id: String,
    pub role: PluginContextRole,
    pub text: String,
    pub is_hit: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum PluginHitContextOutcome {
    Context {
        rows: Vec<PluginContextRow>,
        hit: HitMatch,
    },
    /// The hit's item was removed, or its history replaced, since the search.
    Expired,
    Failed {
        reason: String,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginHitContextResponse {
    pub outcome: PluginHitContextOutcome,
}

/// Ask to open a hit in the transcript. Only hits at most 600 messages deep may be opened
/// (`A16`); the shim arms one bounded first response for one native load. A hit whose depth
/// the search measured is refused up front past the limit; one without a measured depth is
/// armed, and the Gateway's newest-through-hit read decides its depth at the fresh cut.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginOpenHitRequest {
    pub session_id: String,
    pub hit: SearchHitRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth_at_cut: Option<u32>,
    /// The cut the depth was measured at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub witnessed_cut_n: Option<DecimalPosition>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum PluginOpenHitOutcome {
    /// One first-page load acknowledged with `load_token` receives the bounded first response.
    Armed {
        load_token: String,
        message_id: String,
    },
    TooDeep {
        depth: u32,
        limit: u32,
    },
    Refused {
        reason: String,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginOpenHitResponse {
    pub outcome: PluginOpenHitOutcome,
}

/// How a claimed search-open load ended, sent to the plugin as an event.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum PluginSearchOpenEvent {
    /// The bounded first response holds every message down to the hit.
    Opened {
        session_id: String,
        load_token: String,
        message_id: String,
        hit_depth: u32,
    },
    /// The hit moved deeper than the limit at the fresh cut; an ordinary page was served.
    DeclinedTooDeep {
        session_id: String,
        load_token: String,
        limit: u32,
    },
    /// The arm retired without opening (aborted load, expired arm or failed read).
    Retired {
        session_id: String,
        load_token: String,
        reason: String,
    },
}
