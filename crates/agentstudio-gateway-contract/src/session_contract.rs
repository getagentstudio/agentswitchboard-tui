use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::session_read_wire::DecimalPosition;

#[derive(Clone, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionRef {
    pub endpoint: EndpointRef,
    pub session_id: String,
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EndpointRef {
    pub service_id: String,
    pub endpoint_id: String,
}

impl SessionRef {
    pub fn is_valid(&self) -> bool {
        let service_id = self.endpoint.service_id.as_bytes();
        let endpoint_id = self.endpoint.endpoint_id.as_bytes();
        service_id.len() == 36
            && service_id
                .iter()
                .enumerate()
                .all(|(index, byte)| match index {
                    8 | 13 | 18 | 23 => *byte == b'-',
                    _ => byte.is_ascii_digit() || (b'a'..=b'f').contains(byte),
                })
            && (1..=64).contains(&endpoint_id.len())
            && endpoint_id.first().is_some_and(u8::is_ascii_lowercase)
            && endpoint_id
                .iter()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
            && (1..=4096).contains(&self.session_id.len())
            && !self.session_id.contains('\0')
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InspectArguments {
    pub target: SessionRef,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ObserveArguments {
    pub target: SessionRef,
    pub timeout_seconds: u64,
    pub max_events: usize,
    pub max_bytes: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_sequence: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u64>,
}

/// What an inspect found for one session: whether it is running or only saved (the Router's
/// own `InspectBody`, at the pinned read contract). Inspecting never pins, loads or starts it.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InspectResult {
    pub target: SessionRef,
    pub readiness: SessionReadiness,
    pub history: HistoryAvailability,
}

/// Whether the session is running or only saved (adopted `SessionReadiness`). The saved head
/// is the last committed event when inspect read it, not a promise that it is still the latest.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum SessionReadiness {
    /// An agent program is running the session; its saved history and live run can be read.
    Live {
        history_id: String,
        saved_head: DecimalPosition,
        router_run_id: String,
    },
    /// The session's history is saved and no agent program runs it. Reading never starts one.
    SavedNotLoaded {
        history_id: String,
        saved_head: DecimalPosition,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum HistoryAvailability {
    Available,
}
