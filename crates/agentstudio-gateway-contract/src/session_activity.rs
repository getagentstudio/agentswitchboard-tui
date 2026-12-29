//! A bounded local read. No approval identity or decision crosses this boundary.
use crate::session_contract::SessionRef;
use serde::{Deserialize, Serialize};
pub const MAX_ACTIVITY_TARGETS: usize = 8;
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivityQuery {
    pub targets: Vec<SessionRef>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(
    tag = "state",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Activity {
    Running {
        turn_id: String,
        waiting: Option<u8>,
    },
    Idle,
    Unknown,
}
impl Activity {
    pub fn checked(self) -> Self {
        if matches!(&self,Self::Running{turn_id,waiting} if turn_id.trim().is_empty() || turn_id.len()>1024 || waiting.is_some_and(|n|n>99))
        {
            Self::Unknown
        } else {
            self
        }
    }
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivityRow {
    pub target: SessionRef,
    pub activity: Activity,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivityReply {
    pub rows: Vec<ActivityRow>,
}
