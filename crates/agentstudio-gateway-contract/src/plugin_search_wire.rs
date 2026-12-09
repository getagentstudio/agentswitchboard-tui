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
    pub hit: SearchHitRef,
    pub matched_field: SearchMatchedField,
    pub snippet: String,
    /// 1 is the newest whole message.
    pub depth_at_cut: u32,
    pub cut: SessionPosition,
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

/// Ask to open a hit in the transcript. Only hits at most 600 messages deep at the search's
/// cut may be opened (`A16`); the shim arms one bounded first response for one native load.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginOpenHitRequest {
    pub session_id: String,
    pub hit: SearchHitRef,
    pub depth_at_cut: u32,
    /// The cut the depth was measured at.
    pub witnessed_cut_n: DecimalPosition,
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
