//! Only model and mode choices survive a Router restart. The current authorized
//! reply owns the agent set, endpoints and folders.
use serde_json::Value;
use std::{collections::HashMap, sync::Mutex};
use switchboard_session_calls::session_client::{
    AgentMode, AgentModel, AgentProgram, Catalogue, StartOptions,
};
use workspace_ids::MachineId;

struct Choices {
    program: AgentProgram,
    models: Vec<AgentModel>,
    modes: Vec<AgentMode>,
}
#[derive(Default)]
pub(super) struct StartCatalog(Mutex<HashMap<MachineId, Vec<Choices>>>);

impl StartCatalog {
    pub fn fill(&self, machine: MachineId, reply: Value) -> Value {
        let Ok(mut options) = serde_json::from_value::<StartOptions>(reply.clone()) else {
            return reply;
        };
        let Ok(mut cache) = self.0.lock() else {
            return reply;
        };
        let entries = cache.entry(machine).or_default();
        for agent in &mut options.agents {
            let saved = entries
                .iter_mut()
                .find(|item| item.program == agent.agent_program);
            if !agent.models.is_empty() && !agent.modes.is_empty() {
                let choices = Choices {
                    program: agent.agent_program,
                    models: agent.models.clone(),
                    modes: agent.modes.clone(),
                };
                match saved {
                    Some(slot) => *slot = choices,
                    None => entries.push(choices),
                }
            } else if let Some(saved) = saved {
                if agent.models.is_empty() {
                    agent.models.clone_from(&saved.models);
                }
                if agent.modes.is_empty() {
                    agent.modes.clone_from(&saved.modes);
                }
                agent.catalogue = Catalogue::LastSeen;
            }
        }
        serde_json::to_value(options).unwrap_or(reply)
    }
}

#[cfg(test)]
#[path = "start_catalog_test.rs"]
mod tests;
