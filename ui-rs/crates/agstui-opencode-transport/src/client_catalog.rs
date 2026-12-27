//! Catalogs are scoped to the selected machine, workspace and active session.
use crate::{
    SwitchboardTransport,
    client_selection::{CatalogNotice, Home, HomeCatalog, agent_label, endpoint_program, program},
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

pub const READ_FAILED: &str = "The Mac didn't answer. Try again.";

pub(crate) fn denied(message: &str) -> Response {
    json_response(400, json!({"error":message,"message":message}))
}

impl SwitchboardTransport {
    pub fn with_launch_directory(mut self, cwd: Option<String>) -> Self {
        self.launch_directory =
            cwd.filter(|path| path.starts_with('/') && !path.chars().any(char::is_control));
        self
    }
    pub fn workspace_name(&self, id: &str) -> Option<String> {
        self.lock()
            .selection
            .workspaces
            .as_ref()?
            .iter()
            .find(|w| w.workspace_id == id)?
            .name
            .clone()
    }
    fn wide(&self) -> bool {
        self.wide_footer.load(std::sync::atomic::Ordering::Relaxed)
    }
    pub fn set_columns(&self, columns: u16) {
        let wide = columns >= 80;
        if self
            .wide_footer
            .swap(wide, std::sync::atomic::Ordering::Relaxed)
            != wide
        {
            self.invalidate_lists();
        }
    }
    pub fn home_is_current(&self) -> bool {
        let screen = self.lock();
        screen.focused.is_none()
            && screen.pending_focus.is_none()
            && screen.selection.pending.is_none()
    }
    pub fn start_folder(&self) -> Option<String> {
        let home = self.home_context()?;
        home.folder.or_else(|| {
            let screen = self.lock();
            let cache = screen.selection.home.as_ref()?;
            if home.workspace.as_ref() != Some(&cache.workspace) || home.endpoint != cache.endpoint
            {
                return None;
            }
            cache.result.get()?.as_ref().ok()?.folders.first().cloned()
        })
    }
    pub fn start_location(&self) -> String {
        let Some(home) = self.home_context() else {
            return "Choose a folder (F5)".into();
        };
        self.start_folder().map_or_else(
            || "Choose a folder (F5)".into(),
            |_| {
                let mac = agstui_projection::SanitizedText::sanitize(&home.label);
                format!("on {}", mac.as_str())
            },
        )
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
                chosen
                    .label
                    .as_ref()
                    .or_else(|| last.and_then(|row| row.machine_label.as_ref()))
                    .filter(|name| {
                        !name.trim().is_empty()
                            && *name != &chosen.machine_id
                            && name.as_str() != "this-mac"
                    })
                    .cloned()
                    .unwrap_or_else(|| {
                        if chosen.this_mac {
                            "this Mac".into()
                        } else {
                            "another Mac".into()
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
                    .as_ref()
                    .filter(|label| {
                        !label.trim().is_empty()
                            && *label != &row.machine_id
                            && label.as_str() != "this-mac"
                    })
                    .cloned()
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
        let failure = if matches!(&tool, ClientTool::SessionSettingsChange { .. }) {
            words::setting(client::SettingReason::NotKnown, "")
        } else {
            READ_FAILED.into()
        };
        let bytes = run_with_budget(
            self.clock.as_ref(),
            METADATA_CALL_BUDGET,
            self.backend.client_tool(tool),
        )
        .await
        .map_err(|_| failure.clone())?;
        match serde_json::from_value::<Routed<ClientReply<T>>>(bytes)
            .map_err(|_| failure.clone())?
        {
            Routed::Reply(ClientReply::Answer(answer)) => Ok(answer),
            Routed::Reply(ClientReply::End(client::ClientEnding::Refused)) => {
                Err(words::action(client::ActionReason::NotOwner, ""))
            }
            Routed::Reply(ClientReply::End(client::ClientEnding::Unavailable { .. })) => {
                Err(failure)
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
        let screen = self.lock();
        let home = screen.focused.is_none();
        let directory = screen
            .selection
            .current
            .as_ref()
            .map(|(_, caps)| {
                caps.working_directory
                    .clone()
                    .unwrap_or_else(|| "folder not known".into())
            })
            .unwrap_or_else(|| UNREPORTED_FOLDER.into());
        drop(screen);
        let directory = if home {
            self.start_folder().unwrap_or_default()
        } else {
            directory
        };
        for name in [
            "agent.updated",
            "provider.updated",
            "model.updated",
            "command.updated",
            "skill.updated",
        ] {
            let _ = self.events.send(self.event_at(name, json!({}), &directory));
        }
    }
    pub async fn refresh_picker(&self, target: Option<SessionRef>) {
        if let Some(target) = target {
            if self.lock().focused.as_ref() == Some(&target) {
                self.refresh_choices(target, true).await;
            }
        } else {
            self.retry_home_catalog();
        }
    }
    pub fn retry_home_catalog(&self) {
        let mut screen = self.lock();
        if screen.focused.is_none() {
            screen.selection.home = None;
            drop(screen);
            self.invalidate_lists();
        }
    }
    pub fn catalog_notice(&self) -> Option<String> {
        self.lock()
            .selection
            .catalog_notice
            .as_ref()
            .map(|notice| match notice {
                CatalogNotice::OlderRouter(text) | CatalogNotice::ChoicesUnavailable(text) => {
                    text.clone()
                }
            })
    }
    pub fn show_home(&self) {
        let mut state = self.lock();
        self.detach_locked(&mut state);
        state.selection.home = None;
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
        let reply = run_with_budget(
            self.clock.as_ref(),
            METADATA_CALL_BUDGET,
            self.backend.session_capabilities(arguments),
        )
        .await;
        use agentstudio_gateway_contract::session_commands_ext_wire::SessionCapabilitiesReply;
        let mut screen = self.lock();
        if screen.focused.as_ref() != Some(&target) {
            return;
        }
        let capabilities = match reply {
            Ok(SessionCapabilitiesReply::Ready { capabilities }) => capabilities,
            other => {
                let label = screen
                    .selection
                    .last
                    .as_ref()
                    .and_then(|s| s.machine_label.as_deref())
                    .unwrap_or("this Mac");
                let message = match other {
                    Ok(SessionCapabilitiesReply::Unavailable { reason })
                        if reason == "olderGateway" =>
                    {
                        CatalogNotice::OlderRouter(words::RESTART_GATEWAY.into())
                    }
                    Ok(SessionCapabilitiesReply::Unavailable { reason })
                        if reason == "olderRouter" =>
                    {
                        CatalogNotice::OlderRouter(words::older(label))
                    }
                    Ok(SessionCapabilitiesReply::Unavailable { reason }) if reason == "refused" => {
                        CatalogNotice::ChoicesUnavailable(words::action(
                            client::ActionReason::NotOwner,
                            "",
                        ))
                    }
                    _ => CatalogNotice::ChoicesUnavailable(READ_FAILED.to_owned()),
                };
                screen.selection.catalog_notice = Some(message);
                // A failed read publishes no new choices. Keep the current lists.
                return;
            }
        };
        screen.selection.catalog_notice =
            if capabilities.models.is_empty() && capabilities.modes.is_empty() {
                Some(CatalogNotice::ChoicesUnavailable(words::action(
                    client::ActionReason::NoCatalogue,
                    program(capabilities.agent_program).1,
                )))
            } else {
                None
            };
        screen.selection.folder = capabilities.working_directory.clone();
        if let Some(attachment) = screen.attachment.as_mut().filter(|a| a.target == target) {
            attachment.agent_name = program(capabilities.agent_program).1;
        }
        screen.selection.current = Some((target, *capabilities));
        drop(screen);
        if notify {
            self.invalidate_lists();
        }
    }
    pub(crate) async fn catalog_response(&self, path: &str, url: &url::Url) -> Option<Response> {
        // OpenCode stores each returned collection under the response location.
        let requested = url
            .query_pairs()
            .find(|(k, _)| k == "location[directory]")
            .map(|(_, v)| v.into_owned());
        let directory = requested.as_deref().unwrap_or(UNREPORTED_FOLDER);
        // List and focus changes replace both the available agents and their
        // models. Never answer half of a catalog from an in-flight selection.
        let navigation = self.session_navigation.lock().await;
        {
            let screen = self.lock();
            if let Some(target) = &screen.focused {
                let mut lists = Lists::default();
                let Some((_, caps)) = screen
                    .selection
                    .current
                    .as_ref()
                    .filter(|(t, _)| t == target)
                else {
                    let agent = endpoint_program(&target.endpoint)?;
                    lists.add(agent, &[], &[], &SessionChoices::default());
                    let name = program(agent).1;
                    if let Some(row) = lists.agents.first_mut() {
                        row["id"] = name.into();
                        row["name"] = name.into();
                    }
                    if let Some(provider) = lists.providers.first_mut() {
                        provider["name"] = "".into();
                    }
                    return lists.response(path, directory, self.wide());
                };
                lists.add(caps.agent_program, &caps.modes, &caps.models, &caps.current);
                lists.skills=caps.skills.iter().map(|s|json!({"id":s.name,"name":s.name,"description":s.description,"path":format!("/{}",s.name),"content":""})).collect();
                lists.commands = caps
                    .commands
                    .iter()
                    .map(|c| json!({"name":c.name,"description":c.description}))
                    .collect();
                return lists.response(path, directory, self.wide());
            }
        }
        let Some(home) = self.home_context() else {
            let mut screen = self.lock();
            if screen.focused.is_none()
                && matches!(
                    screen.core.session_list(),
                    SessionListViewState::Error { .. } | SessionListViewState::Loaded { .. }
                )
            {
                screen.selection.catalog_notice =
                    Some(CatalogNotice::ChoicesUnavailable(READ_FAILED.to_owned()));
                return Lists::default().response(path, directory, self.wide());
            }
            return None;
        };
        // Preview the machine catalog without committing the workspace selection.
        let Some(workspace) = home.workspace.as_ref().or_else(|| home.workspaces.first()) else {
            use agentstudio_gateway_contract::session_commands_ext_wire::SessionCreateRefusalReason;
            let reason = words::start(SessionCreateRefusalReason::WorkspaceRequired, &home.label);
            self.lock().selection.catalog_notice = Some(CatalogNotice::ChoicesUnavailable(reason));
            return Lists::default().response(path, directory, self.wide());
        };
        let cache = {
            let mut state = self.lock();
            let cached = &mut state.selection.home;
            if cached
                .as_ref()
                .is_none_or(|c| c.workspace != *workspace || c.endpoint != home.endpoint)
            {
                *cached = Some(HomeCatalog {
                    workspace: workspace.clone(),
                    endpoint: home.endpoint.clone(),
                    result: Default::default(),
                });
            }
            cached.as_ref()?.result.clone()
        };
        drop(navigation);
        let result = cache
            .get_or_init(|| self.start_options(&home, workspace))
            .await;
        let mut lists = Lists::default();
        let mut state = self.lock();
        if state.focused.is_some()
            || state
                .selection
                .home
                .as_ref()
                .is_none_or(|c| !std::sync::Arc::ptr_eq(&cache, &c.result))
        {
            // An obsolete Home read must never install the session fallback.
            return Some(denied(READ_FAILED));
        }
        let options = match result {
            Ok(options) if !options.agents.is_empty() => options,
            failed => {
                state.selection.catalog_notice = Some(CatalogNotice::ChoicesUnavailable(
                    failed
                        .as_ref()
                        .err()
                        .cloned()
                        .unwrap_or_else(|| READ_FAILED.into()),
                ));
                drop(state);
                self.notify_change();
                return lists.response(path, directory, self.wide());
            }
        };
        state.selection.catalog_notice = None;
        drop(state);
        self.notify_change();
        for agent in &options.agents {
            lists.add(
                agent.agent_program,
                &agent.modes,
                &agent.models,
                &SessionChoices::default(),
            );
        }
        lists.response(path, directory, self.wide())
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
        let auto = AgentMode {
            id: "auto".into(),
            name: "Auto".into(),
        };
        let missing_auto = (!modes.iter().any(|m| m.id == "auto")).then_some(&auto);
        let present = current
            .mode
            .as_ref()
            .filter(|id| *id != "auto" && !modes.iter().any(|m| m.id == **id))
            .map(|id| AgentMode {
                id: id.clone(),
                name: id.clone(),
            });
        for mode in missing_auto
            .into_iter()
            .chain(modes)
            .chain(present.as_ref())
        {
            let model = current
                .model
                .as_ref()
                .filter(|m| models.iter().any(|offered| offered.id == **m))
                .or_else(|| models.first().map(|m| &m.id));
            let label = agent_label(agent, modes, &mode.id);
            self.agents.push(json!({
                "id":label,"name":label,"mode":"primary","hidden":false,
                "model":{"providerID":id,"id":model},
                "request":{"settings":{},"headers":{},"body":{}},"permissions":[]
            }));
        }
    }
    fn response(self, path: &str, directory: &str, wide: bool) -> Option<Response> {
        let data = match path {
            "agent" => json!(self.agents),
            "provider" => json!(self.providers),
            "model" => {
                let mut models = self.models;
                // Deprecated rows are excluded from the model picker. Historical
                // answers still need their unknown model to resolve without an ID.
                if !models.is_empty() {
                    let mut unknown = crate::opencode_route_table::gateway_model();
                    let fields = unknown.as_object_mut()?;
                    fields.insert("id".into(), "unreported".into());
                    fields.insert("modelID".into(), "unreported".into());
                    fields.insert(
                        "name".into(),
                        if wide { "model not known" } else { "" }.into(),
                    );
                    fields.insert("status".into(), "deprecated".into());
                    fields.insert("enabled".into(), false.into());
                    models.push(unknown);
                }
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
fn models_variant(efforts: &[String]) -> Vec<Value> {
    efforts.iter().map(|id| json!({"id":id})).collect()
}
