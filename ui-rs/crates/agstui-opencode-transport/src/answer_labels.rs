//! A watched turn uses the selection reported while it was running.
use crate::client_selection::program;
use agentstudio_gateway_contract::session_commands_ext_wire::client::SessionCapabilities;
use agstui_projection::ProjectedMessage;
use serde_json::{Value, json};
use std::collections::HashMap;

pub(crate) struct AnswerLabels {
    pub usage: crate::usage_readings::UsageWindow,
    pub agent: &'static str,
    pub(crate) turns: HashMap<String, Option<StartingModel>>,
    pub tools: agstui_projection::ToolActivity,
    pub pending_rows: std::cell::RefCell<crate::pending_tools::PendingTools>,
    pub compactions: std::collections::HashSet<String>,
}

#[derive(PartialEq, Eq)]
pub(crate) struct StartingModel {
    pub provider: &'static str,
    pub id: String,
    pub name: String,
    effort: Option<String>,
}

impl StartingModel {
    fn from_capabilities(caps: &SessionCapabilities) -> Option<Self> {
        let id = caps
            .current
            .model
            .as_deref()
            .filter(|id| !id.is_empty() && *id != "default")?;
        let model = caps.models.iter().find(|m| m.id == id);
        Some(Self {
            provider: program(caps.agent_program).0,
            id: id.to_owned(),
            name: model.map_or_else(|| id.to_owned(), |m| m.name.clone()),
            effort: caps.current.effort.clone(),
        })
    }
}

impl AnswerLabels {
    pub fn new(agent: &'static str) -> Self {
        Self {
            agent,
            turns: HashMap::new(),
            usage: Default::default(),
            tools: Default::default(),
            pending_rows: Default::default(),
            compactions: Default::default(),
        }
    }

    pub fn observe_start(&mut self, turn: &str, caps: Option<&SessionCapabilities>) {
        self.turns
            .entry(turn.to_owned())
            .or_insert_with(|| caps.and_then(StartingModel::from_capabilities));
    }

    pub fn correct(&mut self, turn: &str, caps: &SessionCapabilities) -> bool {
        let Some(previous) = self.turns.get_mut(turn) else {
            return false;
        };
        let next = StartingModel::from_capabilities(caps);
        if *previous == next {
            return false;
        }
        *previous = next;
        true
    }

    pub fn models(&self) -> impl Iterator<Item = &StartingModel> {
        self.turns.values().flatten()
    }

    pub fn model(&self, message: &ProjectedMessage) -> Value {
        match message
            .turn_id
            .as_ref()
            .and_then(|turn| self.turns.get(turn))
            .and_then(Option::as_ref)
        {
            Some(m) => json!({"providerID":m.provider,"id":m.id,"variant":m.effort}),
            None => crate::transcript_rows::unreported_model(),
        }
    }

    pub fn label(&self, row: &mut Value, message: &ProjectedMessage) {
        if row.get("type").and_then(Value::as_str) == Some("assistant")
            && let Some(fields) = row.as_object_mut()
        {
            fields.insert("agent".into(), self.agent.into());
            fields.insert("model".into(), self.model(message));
        }
    }
}

#[cfg(test)]
#[path = "answer_labels_test.rs"]
mod tests;
