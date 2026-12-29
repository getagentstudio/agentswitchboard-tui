//! Pending calls in pages the OpenCode store still holds after the projection moves on.
//! Only unsettled calls need correction. Never retain the surrounding transcript.
use crate::{
    SwitchboardTransport,
    tool_parts::{CallTime, tool_parts},
};
use agentstudio_gateway_contract::session_read_wire::DecimalPosition;
use agstui_projection::{
    ProjectedItem, ProjectedMessage, ProjectedToolCall, ProjectedToolState as State, ToolActivity,
};
use serde_json::json;
use std::collections::{HashMap, HashSet};

struct PendingTool {
    message: String,
    turn: Option<String>,
    position: DecimalPosition,
    call: Box<ProjectedToolCall>,
}

#[derive(Default)]
pub(crate) struct PendingTools(HashMap<String, PendingTool>);

impl PendingTools {
    pub fn remember(&mut self, message: &ProjectedMessage, inactive: Option<&str>) {
        for item in &message.items {
            let ProjectedItem::ToolCall(call) = item else {
                continue;
            };
            if matches!(call.state, State::Pending | State::Running { .. })
                && inactive != Some("Stopped")
            {
                self.0.insert(
                    call.item_id.clone(),
                    PendingTool {
                        message: message.stable_id.clone(),
                        turn: message.turn_id.clone(),
                        position: message.position,
                        call: call.clone(),
                    },
                );
            } else {
                self.0.remove(&call.item_id);
            }
        }
    }

    pub fn update_older(
        &mut self,
        owner: &SwitchboardTransport,
        session: &str,
        old: &ToolActivity,
        new: &ToolActivity,
        retained: &HashSet<&String>,
    ) {
        self.0.retain(|_, row| {
            if retained.contains(&row.message) {
                return true;
            }
            let before = old.label_at(row.turn.as_deref(), row.position);
            let after = new.label_at(row.turn.as_deref(), row.position);
            if before != after {
                let render = |inactive| {
                    tool_parts(
                        &row.call,
                        CallTime {
                            inactive,
                            ..Default::default()
                        },
                    )
                };
                let prior = json!({"content":render(before)});
                let now = json!(render(after));
                if let Some(parts) = now.as_array() {
                    owner.emit_tool_changes(session, &row.message, parts, Some(&prior));
                }
            }
            after != Some("Stopped")
        });
    }
}
