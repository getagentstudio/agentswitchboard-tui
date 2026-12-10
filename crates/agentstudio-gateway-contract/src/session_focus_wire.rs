//! The `session_focus` tool: the screen tells the gateway which session it shows now, so the
//! daemon offers that session's bytes first (R10, M11, M13).
//!
//! Each switch carries the screen's own switch number, counted from 1 and rising with every
//! switch. A number at or below the one the gateway already took is a late or repeated switch:
//! it is answered, not applied, so the screen ends on its newest switch however the calls race.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::session_contract::SessionRef;

/// The arguments of the `session_focus` tool.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionFocusArguments {
    /// The session the screen shows now.
    pub target: SessionRef,
    /// The screen's switch number for this switch: 1 or more, rising with every switch.
    pub switch_number: u64,
}

/// How the gateway took one switch.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionFocusResult {
    /// True when this switch is now the one the gateway follows; false when a switch with
    /// this number or a higher one was taken before it.
    pub accepted: bool,
    /// The switch number the gateway follows after this call.
    pub current_switch_number: u64,
}

/// The plugin's `focus` call: the OpenCode screen now shows `session_id` (M13). The shim turns
/// it into the next switch number and a `session_focus` call to the gateway.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginFocusRequest {
    pub session_id: String,
}

/// How the shim took the screen's switch.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginFocusResponse {
    /// The shim's switch number after this call; unchanged when the session was already on
    /// the screen.
    pub switch_number: u64,
    /// True when the session was marked stale and the switch started its reload (R39).
    pub stale_reload: bool,
}
