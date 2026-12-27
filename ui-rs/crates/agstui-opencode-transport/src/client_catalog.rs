//! Catalogs are scoped to the selected machine, workspace and active session.
use crate::{
    SwitchboardTransport,
    client_selection::{Home, program},
    opencode_route_table::json_response,
    session_folder::UNREPORTED_FOLDER,
};
use adapter_api::transport::Response;
use agentstudio_gateway_contract::{
    session_commands_ext_wire::{
        ClientTool, Routed,
        client::{
            self, AgentMode, AgentModel, AgentProgram, ClientReply, SessionChoices, StartOptions,
        },
    },
    session_contract::SessionRef,
};
use agstui_driving_core::{METADATA_CALL_BUDGET, SessionListViewState, run_with_budget};
use agstui_projection::router_reason_words as words;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

pub(crate) fn denied(message: &str) -> Response {
    json_response(400, json!({"error":message,"message":message}))
}

impl SwitchboardTransport {
    pub fn with_launch_directory(mut self, cwd: Option<String>) -> Self {
        self.launch_directory =
            cwd.filter(|path| path.starts_with('/') && !path.chars().any(char::is_control));
        self
    }
    pub fn needs_workspace(&self) -> bool {
        self.home_context()
            .is_some_and(|home| home.workspace.is_none() && home.workspaces.len() > 1)
    }
    pub(crate) fn home_context(&self) -> Option<Home> {
        let screen = self.lock();
        let SessionListViewState::Loaded { sessions, .. } = screen.core.session_list() else {
            return None;
        };
        let selection = &screen.selection;
        let last = selection.last.as_ref();
        let (machine, label, endpoint, local) = if let Some(machines) = &selection.machines {
            let chosen = if let Some(last) = last {
                machines.iter().find(|m| m.machine_id == last.machine_id)?
            } else if let Some((_, pinned)) = &self.launch_machine {
                machines.iter().find(|m| m.machine_id == *pinned)?
            } else if let [only] = machines.as_slice() {
                only
            } else {
                machines.iter().find(|m| m.this_mac)?
            };
            let endpoint = last
                .and_then(|row| row.endpoint.as_ref())
                .filter(|ep| chosen.endpoints.contains(ep))
                .or_else(|| chosen.endpoints.first())?;
            (
                chosen.machine_id.clone(),
                chosen.label.clone().unwrap_or_else(|| {
                    if chosen.this_mac {
                        "this Mac".into()
                    } else {
                        chosen.machine_id.clone()
                    }
                }),
                endpoint.clone(),
                chosen.this_mac,
            )
        } else {
            let row = last.or_else(|| sessions.first())?;
            if last.is_none() && sessions.iter().any(|s| s.machine_id != row.machine_id) {
                return None;
            }
            (
                row.machine_id.clone(),
                row.machine_label
                    .clone()
                    .unwrap_or_else(|| "this Mac".into()),
                row.endpoint.clone()?,
                false,
            )
        };
        let mut workspaces = match &selection.workspaces {
            Some(entries) => entries
                .iter()
                .map(|w| w.workspace_id.clone())
                .collect::<Vec<_>>(),
            None => sessions
                .iter()
                .filter(|row| row.machine_id == machine)
                .filter_map(|s| s.workspace_id.clone())
                .collect(),
        };
        workspaces.sort();
        workspaces.dedup();
        let workspace = selection
            .workspace
            .clone()
            .or_else(|| last?.workspace_id.clone())
            .or_else(|| self.list_arguments().workspace_id)
            .filter(|id| workspaces.contains(id))
            .or_else(|| match workspaces.as_slice() {
                [one] => Some(one.clone()),
                _ => None,
            });
        let folder = selection.folder.clone().or_else(|| {
            if local {
                self.launch_directory.clone()
            } else {
                None
            }
        });
        Some(Home {
            machine,
            label,
            endpoint,
            workspaces,
            workspace,
            folder,
        })
    }
    pub(crate) async fn router_tool<T: DeserializeOwned>(
        &self,
        tool: ClientTool,
        mac: &str,
    ) -> Result<T, String> {
        let bytes = run_with_budget(
            self.clock.as_ref(),
            METADATA_CALL_BUDGET,
            self.backend.client_tool(tool),
        )
        .await
        .map_err(|_| words::UNKNOWN_OUTCOME.to_owned())?;
        match serde_json::from_value::<Routed<ClientReply<T>>>(bytes)
            .map_err(|_| words::UNKNOWN_OUTCOME.to_owned())?
        {
            Routed::Reply(ClientReply::Answer(answer)) => Ok(answer),
            Routed::Reply(ClientReply::End(client::ClientEnding::Refused)) => {
                Err(words::action(client::ActionReason::NotOwner, ""))
            }
            Routed::Reply(ClientReply::End(client::ClientEnding::Unavailable { .. })) => {
                Err(words::UNKNOWN_OUTCOME.to_owned())
            }
            Routed::Older(_) => Err(words::older(mac)),
        }
    }
    pub(crate) async fn start_options(
        &self,
        home: &Home,
        workspace: &str,
    ) -> Result<StartOptions, String> {
        self.router_tool(
            ClientTool::SessionStartOptions {
                endpoint: home.endpoint.clone(),
                workspace_id: workspace.into(),
            },
            &home.label,
        )
        .await
    }
    pub(crate) fn invalidate_lists(&self) {
        for name in [
            "agent.updated",
            "provider.updated",
            "model.updated",
            "command.updated",
            "skill.updated",
        ] {
            self.emit(name, json!({}));
        }
    }
    pub fn catalog_notice(&self) -> Option<String> {
        self.lock().selection.catalog_notice.clone()
    }
    pub fn show_home(&self) {
        let mut state = self.lock();
        self.detach_locked(&mut state);
        state.selection.current = None;
        state.selection.catalog_notice = None;
        state.selection.mode = None;
        drop(state);
        self.invalidate_lists();
        self.notify_change();
    }
    pub(crate) async fn refresh_choices(&self, target: SessionRef, notify: bool) {
        use agentstudio_gateway_contract::session_commands_ext_wire::SessionCapabilitiesArguments;
        let arguments = SessionCapabilitiesArguments {
            target: target.clone(),
        };
        let Ok(reply) = run_with_budget(
            self.clock.as_ref(),
            METADATA_CALL_BUDGET,
            self.backend.session_capabilities(arguments),
        )
        .await
        else {
            return;
        };
        use agentstudio_gateway_contract::session_commands_ext_wire::SessionCapabilitiesReply;
        let capabilities = match reply {
            SessionCapabilitiesReply::Ready { capabilities } => capabilities,
            SessionCapabilitiesReply::Unavailable { reason } => {
                if reason == "olderRouter" {
                    let mut screen = self.lock();
                    if screen.focused.as_ref() == Some(&target) {
                        let label = screen
                            .selection
                            .last
                            .as_ref()
                            .and_then(|s| s.machine_label.as_deref())
                            .unwrap_or("this Mac");
                        let notice = words::older(label);
                        screen.selection.catalog_notice = Some(notice);
                    }
                }
                return;
            }
        };
        let mut screen = self.lock();
        if screen.focused.as_ref() != Some(&target) {
            return;
        }
        screen.selection.catalog_notice =
            if capabilities.models.is_empty() && capabilities.modes.is_empty() {
                Some(words::action(
                    client::ActionReason::NoCatalogue,
                    program(capabilities.agent_program).1,
                ))
            } else {
                None
            };
        screen.selection.folder = capabilities.working_directory.clone();
        screen.selection.current = Some((target, *capabilities));
        drop(screen);
        if notify {
            self.invalidate_lists();
        }
    }
    pub(crate) async fn catalog_response(&self, path: &str) -> Option<Response> {
        let focused = self.lock().focused.clone();
        if let Some(target) = focused.clone() {
            if matches!(path, "model" | "agent" | "skill" | "command") {
                self.refresh_choices(target.clone(), false).await;
            }
            let screen = self.lock();
            if screen.focused != focused {
                return None;
            }
            let (_, caps) = screen
                .selection
                .current
                .as_ref()
                .filter(|(t, _)| t == &target)?;
            let mut lists = Lists::default();
            lists.add(caps.agent_program, &caps.modes, &caps.models, &caps.current);
            lists.skills=caps.skills.iter().map(|s|json!({"id":s.name,"name":s.name,"description":s.description,"path":format!("/{}",s.name),"content":""})).collect();
            lists.commands = caps
                .commands
                .iter()
                .map(|c| json!({"name":c.name,"description":c.description}))
                .collect();
            return lists.response(path);
        }
        let home = self.home_context()?;
        // Preview the machine catalog without committing the workspace selection.
        let workspace = home
            .workspace
            .as_ref()
            .or_else(|| home.workspaces.first())?;
        let options = self.start_options(&home, workspace).await.ok()?;
        let mut lists = Lists::default();
        for agent in &options.agents {
            lists.add(
                agent.agent_program,
                &agent.modes,
                &agent.models,
                &SessionChoices::default(),
            );
        }
        if self.lock().focused.is_some() {
            return None;
        }
        lists.response(path)
    }
}

#[derive(Default)]
struct Lists {
    models: Vec<Value>,
    providers: Vec<Value>,
    agents: Vec<Value>,
    skills: Vec<Value>,
    commands: Vec<Value>,
}
impl Lists {
    fn add(
        &mut self,
        agent: AgentProgram,
        modes: &[AgentMode],
        models: &[AgentModel],
        current: &SessionChoices,
    ) {
        let (id, name) = program(agent);
        self.providers.push(
            json!({"id":id,"name":name,"activation":"auto","package":"agstui-opencode-transport"}),
        );
        let default = AgentModel {
            id: "default".into(),
            name: "The agent's own choice".into(),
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
        let default_mode = AgentMode {
            id: current.mode.clone().unwrap_or_else(|| "default".into()),
            name: current.mode.clone().unwrap_or_else(|| "default".into()),
        };
        let modes = if modes.is_empty() {
            std::slice::from_ref(&default_mode)
        } else {
            modes
        };
        for mode in modes {
            let model = current
                .model
                .as_ref()
                .filter(|m| models.iter().any(|offered| offered.id == **m))
                .or_else(|| models.first().map(|m| &m.id));
            self.agents.push(json!({"id":format!("{id}/{}",mode.id),"name":format!("{name} · {}",mode.name),"mode":"primary","hidden":false,"model":{"providerID":id,"id":model},"request":{"settings":{},"headers":{},"body":{}},"permissions":[]}));
        }
    }
    fn response(self, path: &str) -> Option<Response> {
        let data = match path {
            "agent" => json!(self.agents),
            "provider" => json!(self.providers),
            "model" => json!(self.models),
            "model/default" => self.models.first()?.clone(),
            "skill" => json!(self.skills),
            "command" => json!(self.commands),
            _ => return None,
        };
        Some(json_response(
            200,
            json!({"location":{"directory":UNREPORTED_FOLDER},"data":data}),
        ))
    }
}
fn models_variant(efforts: &[String]) -> Vec<Value> {
    efforts.iter().map(|id| json!({"id":id})).collect()
}
