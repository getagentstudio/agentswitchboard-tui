//! Build the OpenCode rows for session and Home catalogs.
use crate::{
    client_selection::{agent_label, default_model, offered_efforts_for_reported_model, program},
    opencode_route_table::json_response,
};
use adapter_api::transport::Response;
use agentstudio_gateway_contract::session_commands_ext_wire::client::{
    AgentLoadState, AgentMode, AgentModel, AgentProgram, SessionCapabilities, SessionChoices,
};
use serde_json::{Value, json};

const NEW_CHAT_START_MODE: &str = "auto";

impl crate::SwitchboardTransport {
    // Resolve against Home's answer, even if the host still shows the old chat's list.
    pub fn home_start_agent(&self, provider: &str) -> Option<String> {
        let state = self.lock();
        let options = state.selection.home.as_ref()?.result.get()?.as_ref().ok()?;
        let available = options
            .agents
            .iter()
            .filter(|a| a.agent_program != AgentProgram::Codex);
        let agent = available.min_by_key(|a| program(a.agent_program).0 != provider)?;
        Some(agent_label(
            agent.agent_program,
            &agent.modes,
            NEW_CHAT_START_MODE,
        ))
    }
}

#[derive(Default)]
pub(super) struct Lists {
    models: Vec<Value>,
    history: Vec<Value>,
    pub(super) providers: Vec<Value>,
    pub(super) agents: Vec<Value>,
    pub(super) skills: Vec<Value>,
    pub(super) commands: Vec<Value>,
}
impl Lists {
    // Keep the last report as display metadata. Only the fallback path
    // may also offer real choices while awaiting a live model report.
    pub(super) fn last_report(&mut self, caps: &SessionCapabilities, label: &str) {
        let fallback = caps.state == AgentLoadState::NotLoaded;
        if fallback {
            self.add(
                caps.agent_program,
                &caps.modes,
                &caps.models,
                &SessionChoices::default(),
            );
        } else {
            self.add(caps.agent_program, &[], &[], &SessionChoices::default());
        }
        if let Some(model) = self
            .models
            .iter_mut()
            .find(|model| model["id"] == "default")
        {
            model["name"] = label.into();
        }
        // OpenCode can display a hidden primary agent by its session ID
        // without offering it alongside the actual modes.
        if !fallback {
            self.agents.clear();
        }
        let (provider, name) = program(caps.agent_program);
        self.agents
            .push(primary_agent(name, provider, Some("default"), fallback));
    }
    pub(super) fn add_home(
        &mut self,
        agent: AgentProgram,
        modes: &[AgentMode],
        models: &[AgentModel],
    ) {
        let choices = std::iter::once(default_model(models))
            .chain(models.iter().filter(|m| m.id != "default").cloned())
            .collect::<Vec<_>>();
        let mut home_modes = modes.to_vec();
        // add() supplies a leading Auto when the Router omitted it.
        home_modes.sort_by_key(|mode| mode.id != NEW_CHAT_START_MODE);
        self.add(agent, &home_modes, &choices, &SessionChoices::default());
        if let Some(provider) = self.providers.last_mut() {
            provider["name"] = program(agent).1.into();
        }
    }

    pub(super) fn add(
        &mut self,
        agent: AgentProgram,
        modes: &[AgentMode],
        models: &[AgentModel],
        current: &SessionChoices,
    ) {
        let id = program(agent).0;
        self.providers.push(
            json!({"id":id,"name":"","activation":"auto","package":"agstui-opencode-transport"}),
        );
        let default = AgentModel {
            id: "default".into(),
            name: "Default".into(),
            efforts: vec![],
        };
        let models = if models.is_empty() {
            std::slice::from_ref(&default)
        } else {
            models
        };
        for model in models {
            let variants = models_variant(&model.efforts);
            self.models.push(json!({"id":model.id,"modelID":model.id,"providerID":id,"name":model.name,"status":"active","enabled":true,"capabilities":{"tools":false,"input":["text"],"output":["text"]},"limit":{"context":0,"output":0},"variants":variants,"time":{"released":0},"cost":[]}));
        }
        let current_model = current.model.as_deref().filter(|value| !value.is_empty());
        if let Some(active) = current_model
            && active != "default"
            && !models.iter().any(|m| m.id == active)
        {
            // Versioned provider reports can be displayed without becoming picker choices.
            let name = agstui_projection::SanitizedText::sanitize(active);
            self.models.push(display_model(
                id,
                active,
                name.as_str(),
                &offered_efforts_for_reported_model(models, current),
            ));
        }
        let model = current_model.or_else(|| models.first().map(|m| m.id.as_str()));
        let auto = AgentMode {
            requires_full_access_approval: false,
            id: "auto".into(),
            name: "Auto".into(),
        };
        let missing_auto = (!modes.iter().any(|m| m.id == "auto")).then_some(&auto);
        let present = current
            .mode
            .as_ref()
            .filter(|id| *id != "auto" && !modes.iter().any(|m| m.id == **id))
            .map(|id| AgentMode {
                requires_full_access_approval: false,
                id: id.clone(),
                name: "Current mode".into(),
            });
        for mode in missing_auto
            .into_iter()
            .chain(modes)
            .chain(present.as_ref())
        {
            let label = agent_label(agent, modes, &mode.id);
            self.agents.push(primary_agent(&label, id, model, false));
        }
    }
    // OpenCode resolves footer references in the model catalogue. Only the
    // attached session needs these names. Neither Home nor model/default sees them.
    pub(super) fn add_history(
        &mut self,
        agent: AgentProgram,
        labels: Option<&crate::answer_labels::AnswerLabels>,
    ) {
        let name = if agent == AgentProgram::Claude {
            "Claude Code"
        } else {
            program(agent).1
        };
        self.history_model("switchboard", "unreported", name);
        if let Some(labels) = labels {
            for model in labels.models() {
                self.history_model(model.provider, &model.id, &model.name);
            }
            if let Some((turn, capacity)) = &labels.usage.latest_context {
                let (provider, id) = turn
                    .as_deref()
                    .and_then(|id| labels.turns.get(id))
                    .and_then(Option::as_ref)
                    .map_or(("switchboard", "unreported"), |m| {
                        (m.provider, m.id.as_str())
                    });
                if let Some(limit) = self
                    .models
                    .iter_mut()
                    .chain(&mut self.history)
                    .find(|row| row["providerID"] == provider && row["id"] == id)
                    .and_then(|row| row.pointer_mut("/limit/context"))
                {
                    *limit = (*capacity).into();
                }
            }
        }
    }

    fn history_model(&mut self, provider: &str, id: &str, name: &str) {
        if self
            .models
            .iter()
            .chain(&self.history)
            .any(|m| m["providerID"] == provider && m["id"] == id)
        {
            return;
        }
        self.history.push(display_model(provider, id, name, &[]));
    }

    pub(super) fn response(self, path: &str, directory: &str) -> Option<Response> {
        let data = match path {
            "agent" => json!(self.agents),
            "provider" => json!(self.providers),
            "model" => {
                let mut models = self.models;
                models.extend(self.history);
                json!(models)
            }
            "model/default" => self.models.first().cloned().unwrap_or(Value::Null),
            "skill" => json!(self.skills),
            "command" => json!(self.commands),
            _ => return None,
        };
        Some(json_response(
            200,
            json!({"location":{"directory":directory},"data":data}),
        ))
    }
}
fn display_model(provider: &str, id: &str, name: &str, efforts: &[String]) -> Value {
    let mut model = crate::opencode_route_table::gateway_model();
    if let Some(fields) = model.as_object_mut() {
        fields.insert("id".into(), id.into());
        fields.insert("modelID".into(), id.into());
        fields.insert("providerID".into(), provider.into());
        fields.insert("name".into(), name.into());
        fields.insert("status".into(), "deprecated".into());
        fields.insert("enabled".into(), false.into());
        fields.insert("variants".into(), models_variant(efforts).into());
    }
    model
}

fn primary_agent(label: &str, provider: &str, model: Option<&str>, hidden: bool) -> Value {
    json!({
        "id":label,"name":label,"mode":"primary","hidden":hidden,
        "model":{"providerID":provider,"id":model},
        "request":{"settings":{},"headers":{},"body":{}},"permissions":[]
    })
}

fn models_variant(efforts: &[String]) -> Vec<Value> {
    efforts.iter().map(|id| json!({"id":id})).collect()
}
