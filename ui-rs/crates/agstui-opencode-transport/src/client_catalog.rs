//! Catalogs are scoped to the selected machine, workspace and active session.
use crate::{
    SwitchboardTransport,
    client_selection::{Home, HomeCatalog, HomeCatalogNotice, endpoint_program, program},
    opencode_route_table::json_response,
    session_folder::UNREPORTED_FOLDER,
};
use adapter_api::transport::Response;
use agentstudio_gateway_contract::{
    session_commands_ext_wire::{
        ClientTool, Routed,
        client::{self, ClientReply, SessionChoices, StartOptions},
    },
    session_contract::SessionRef,
};
use agstui_driving_core::{METADATA_CALL_BUDGET, SessionListViewState, run_with_budget};
use agstui_projection::router_reason_words as words;
use serde::de::DeserializeOwned;
use serde_json::json;

pub use words::CHOICES_READ_FAILED as READ_FAILED;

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
        let machine = self.home_context()?.machine;
        self.lock()
            .selection
            .workspaces
            .as_ref()?
            .iter()
            .find(|w| {
                w.workspace_id == id && w.machine_id.as_ref().is_none_or(|owner| owner == &machine)
            })?
            .name
            .clone()
    }
    // Keep the focus guard alive until its owner finishes. Subscribe before
    // checking so completion between the check and await cannot be lost.
    pub async fn wait_for_home(&self) -> bool {
        loop {
            let changed = self.focus_changed.notified();
            {
                let screen = self.lock();
                if screen.pending_focus.is_none() && screen.selection.pending_start().is_none() {
                    return screen.focused.is_none();
                }
            }
            changed.await;
        }
    }
    pub fn home_list_deadline(&self) -> agentstudio_link_core::LinkSleep {
        self.clock
            .sleep_until(self.clock.now().after(std::time::Duration::from_secs(15)))
    }
    pub fn home_is_current(&self) -> bool {
        let screen = self.lock();
        screen.focused.is_none()
            && screen.pending_focus.is_none()
            && screen.selection.pending_start().is_none()
    }
    pub fn home_offers_agent(&self, label: &str) -> Option<bool> {
        let state = self.lock();
        let home = state.selection.home.as_ref()?;
        let options = home.result.get()?.as_ref().ok()?;
        Some(options.agents.iter().any(|agent| {
            crate::client_selection::mode_id(label, agent.agent_program, &agent.modes, None)
                .is_some()
        }))
    }
    pub fn empty_home_catalogs(&self) -> Vec<&'static str> {
        let state = self.lock();
        let Some(Ok(options)) = state
            .selection
            .home
            .as_ref()
            .and_then(|cache| cache.result.get())
        else {
            return vec![];
        };
        options
            .agents
            .iter()
            .filter(|agent| agent.models.is_empty() && agent.modes.is_empty())
            .map(|agent| program(agent.agent_program).0)
            .collect()
    }
    pub fn start_folder(&self) -> Option<String> {
        self.home_target()?.folder
    }
    pub(crate) fn session_mac(&self, target: &SessionRef) -> String {
        self.lock().target_mac(target)
    }

    pub fn prompt_machine(&self, session: Option<&str>) -> String {
        match session {
            Some(id) => {
                let state = self.lock();
                let target = state
                    .focused
                    .as_ref()
                    .filter(|t| t.session_id == id)
                    .cloned()
                    .or_else(|| self.listed_on(&state, id).ok().map(|(target, _)| target));
                target.as_ref().map_or_else(
                    || crate::client_selection::machine_name(None, None),
                    |target| state.target_mac(target),
                )
            }
            None => self.home_context().map_or_else(
                || crate::client_selection::machine_name(None, None),
                |home| home.label,
            ),
        }
    }
    pub fn start_location(&self) -> String {
        let Some(home) = self.home_context() else {
            return String::new();
        };
        let selection = self.lock();
        let catalog = selection.selection.home.as_ref();
        if catalog.is_none_or(|catalog| catalog.result.get().is_none()) {
            return String::new();
        }
        drop(selection);
        let mac = agstui_projection::SanitizedText::sanitize(&home.label);
        let remote = (!home.local)
            .then_some(mac.as_str())
            .filter(|label| !label.is_empty() && *label != "another Mac");
        match (remote, self.start_folder().is_some()) {
            (Some(name), true) => name.into(),
            (Some(name), false) => format!("{name} · /projects to choose folder"),
            (None, false) => "Choose a folder with /projects".into(),
            (None, true) => String::new(),
        }
    }

    pub fn needs_workspace(&self) -> bool {
        self.home_context()
            .is_some_and(|home| home.workspace.is_none() && home.workspaces.len() > 1)
    }
    pub(crate) fn home_context(&self) -> Option<Home> {
        self.home_context_on(&self.lock())
    }
    pub(crate) fn home_context_on(
        &self,
        screen: &crate::opencode_transport::Screen,
    ) -> Option<Home> {
        let SessionListViewState::Loaded { sessions, .. } = screen.core.session_list() else {
            return None;
        };
        let selection = &screen.selection;
        let last = selection.last.as_ref();
        let shown = selection.home.as_ref().filter(|_| screen.focused.is_none());
        let (machine, label, endpoint, local) = if let Some(machines) = &selection.machines {
            let chosen = if let Some(last) = last {
                machines.iter().find(|m| m.machine_id == last.machine_id)?
            } else if let Some((_, pinned)) = &self.launch_machine {
                machines.iter().find(|m| m.machine_id == *pinned)?
            } else if let Some(offer) = shown {
                machines.iter().find(|m| m.machine_id == offer.machine)?
            } else if let [only] = machines.as_slice() {
                only
            } else {
                machines.iter().find(|m| m.this_mac)?
            };
            let endpoint = shown
                .filter(|c| c.machine == chosen.machine_id)
                .map(|c| &c.endpoint)
                .or_else(|| last.and_then(|row| row.endpoint.as_ref()))
                .filter(|ep| chosen.endpoints.contains(ep))
                .or_else(|| chosen.endpoints.first())?;
            (
                chosen.machine_id.clone(),
                crate::client_selection::machine_name(Some(chosen), last),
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
                crate::client_selection::machine_name(None, Some(row)),
                row.endpoint.clone()?,
                false,
            )
        };
        let mut workspaces = match &selection.workspaces {
            Some(entries) => entries
                .iter()
                .filter(|w| match &w.machine_id {
                    Some(owner) => owner == &machine,
                    // A legacy flat directory cannot assign a grant across Macs.
                    None if selection.machines.as_ref().is_some_and(|all| all.len() > 1) => {
                        sessions.iter().any(|row| {
                            row.machine_id == machine
                                && row.workspace_id.as_ref() == Some(&w.workspace_id)
                        })
                    }
                    None => true,
                })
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
                self.launch_directory.clone().filter(|path| path != "/")
            } else {
                None
            }
        });
        Some(Home {
            local,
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
        let revision = self.lock().focus_revision.clone();
        let options = self
            .router_tool(
                ClientTool::SessionStartOptions {
                    endpoint: home.endpoint.clone(),
                    workspace_id: workspace.into(),
                },
                &home.label,
            )
            .await?;
        let mut state = self.lock();
        if state.focused.is_none() && std::sync::Arc::ptr_eq(&revision, &state.focus_revision) {
            state.selection.remember_options(&home.machine, &options);
        }
        Ok(options)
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
        // OpenCode pins transcript rows to the location seen at mount.
        // A session opened before its catalog arrives starts here.
        if !home && directory != UNREPORTED_FOLDER {
            for name in ["agent.updated", "model.updated"] {
                let _ = self
                    .events
                    .send(self.event_at(name, json!({}), UNREPORTED_FOLDER));
            }
        }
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
            if let Some(catalog) = screen.selection.home.as_mut() {
                // Repeated picker gestures must join a read already serving Enter.
                if catalog.result.get().is_none() {
                    return;
                }
                // Renew the rows without changing the Mac the person saw.
                catalog.result = Default::default();
            }
            drop(screen);
            self.invalidate_lists();
        }
    }
    pub fn send_block(&self, id: &str) -> Option<&'static str> {
        let screen = self.lock();
        let target = screen
            .focused
            .as_ref()
            .filter(|target| target.session_id == id)?;
        if screen.connection.relay_closed() {
            return None;
        }
        screen.action_block(target)
    }

    pub fn catalog_notice(&self) -> Option<String> {
        let state = self.lock();
        if state.focused.is_some() {
            state.selection.focused_notice()
        } else {
            state
                .selection
                .home_notice
                .as_ref()
                .map(|notice| notice.0.clone())
        }
    }
    pub fn show_home(&self) {
        let mut state = self.lock();
        state.selection.leave_provisional_tab();
        state.focus_sequence = state.focus_sequence.wrapping_add(1);
        self.detach_locked(&mut state);
        // A focus RPC has a core target before it has an attached session.
        // Retire it too, so its reply cannot overwrite Home's destination.
        if let Some(target) = state.core.active_focus().cloned() {
            state
                .core
                .apply(agstui_driving_core::DriveEvent::SessionDetached { target });
        }
        state.selection.home = None;
        state.selection.current = None;
        state.selection.home_notice = None;
        state.selection.mode = None;
        drop(state);
        self.invalidate_lists();
        self.notify_change();
    }
    pub fn set_local_commands(&self, names: std::collections::BTreeSet<String>) {
        self.lock().selection.local_commands = names;
    }

    pub(crate) async fn catalog_response(&self, path: &str, url: &url::Url) -> Option<Response> {
        // OpenCode stores each returned collection under the response location.
        let requested = url
            .query_pairs()
            .find(|(k, _)| k == "location[directory]")
            .map(|(_, v)| v.into_owned());
        let directory = requested.as_deref().unwrap_or(UNREPORTED_FOLDER);
        // Home needs the new directory. A mounted chat already owns its choices.
        let needs_navigation = {
            let screen = self.lock();
            screen.focused.is_none() || screen.pending_focus.is_some()
        };
        let navigation = if needs_navigation {
            Some(self.session_navigation.lock().await)
        } else {
            None
        };
        {
            let screen = self.lock();
            if let Some(target) = &screen.focused {
                let mut lists = Lists::default();
                let labels = screen
                    .attachment
                    .as_ref()
                    .filter(|a| &a.target == target)
                    .map(|a| &a.labels);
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
                    if path == "model" {
                        lists.add_history(agent, labels);
                    }
                    return lists.response(path, directory);
                };
                if screen.selection.stale_report()
                    && let Some(label) = screen.selection.last_known.get(target)
                {
                    lists.last_report(caps, label);
                } else {
                    lists.add(caps.agent_program, &caps.modes, &caps.models, &caps.current);
                }
                if path == "model" {
                    lists.add_history(caps.agent_program, labels);
                }
                lists.skills=caps.skills.iter().map(|s|json!({"id":s.name,"name":s.name,"description":s.description,"path":format!("/{}",s.name),"content":""})).collect();
                let mut names = screen
                    .selection
                    .local_commands
                    .iter()
                    .map(String::as_str)
                    .collect::<std::collections::BTreeSet<_>>();
                lists.commands = caps
                    .commands
                    .iter()
                    .map(|c| (&c.name, &c.description))
                    .chain(caps.skills.iter().map(|s| (&s.name, &s.description)))
                    .filter(|(name, _)| names.insert(name.as_str()))
                    .map(|(name, description)| json!({"name":name,"description":description}))
                    .collect();
                return lists.response(path, directory);
            }
        }
        let Some(home) = self.home_context() else {
            let mut screen = self.lock();
            if screen.focused.is_some() {
                return None;
            }
            let reason = match screen.core.session_list() {
                SessionListViewState::Error { message, .. } if message == words::LOGIN_REQUIRED => {
                    words::LOGIN_REQUIRED
                }
                SessionListViewState::Error { .. } => READ_FAILED,
                SessionListViewState::Loaded { .. } => {
                    screen.selection.home_notice = Some(HomeCatalogNotice(READ_FAILED.into()));
                    return Lists::default().response(path, directory);
                }
                SessionListViewState::Loading { .. } | SessionListViewState::Idle => return None,
            };
            screen.selection.home_notice = Some(HomeCatalogNotice(reason.into()));
            return Some(denied(reason));
        };
        // Preview the machine catalog without committing the workspace selection.
        let Some(workspace) = home.workspace.as_ref().or_else(|| home.workspaces.first()) else {
            use agentstudio_gateway_contract::session_commands_ext_wire::SessionCreateRefusalReason;
            let reason = words::start(SessionCreateRefusalReason::WorkspaceRequired, &home.label);
            self.lock().selection.home_notice = Some(HomeCatalogNotice(reason));
            return Lists::default().response(path, directory);
        };
        let cache = {
            let mut state = self.lock();
            let cached = &mut state.selection.home;
            if cached.as_ref().is_none_or(|c| {
                c.machine != home.machine
                    || c.workspace != *workspace
                    || c.endpoint != home.endpoint
            }) {
                *cached = Some(HomeCatalog {
                    first_folder: None,
                    machine: home.machine.clone(),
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
            Err(reason) => {
                state.selection.home_notice = Some(HomeCatalogNotice(reason.clone()));
                drop(state);
                self.notify_change();
                return Some(denied(reason));
            }
            Ok(_) => {
                state.selection.home_notice = Some(HomeCatalogNotice(READ_FAILED.into()));
                drop(state);
                self.notify_change();
                return lists.response(path, directory);
            }
        };
        if let Some(catalog) = state.selection.home.as_mut()
            && catalog
                .first_folder
                .as_ref()
                .is_none_or(|path| !options.folders.contains(path))
        {
            catalog.first_folder = options.folders.first().cloned();
        }
        state.selection.home_notice = None;
        drop(state);
        self.notify_change();
        for agent in &options.agents {
            if agent.agent_program != client::AgentProgram::Codex {
                lists.add_home(agent.agent_program, &agent.modes, &agent.models);
            }
        }
        lists.response(path, directory)
    }
}

#[path = "catalog_rows.rs"]
mod catalog_rows;
use catalog_rows::Lists;

impl crate::opencode_transport::Screen {
    pub(crate) fn target_mac(&self, target: &SessionRef) -> String {
        let row = match self.core.session_list() {
            SessionListViewState::Loaded { sessions, .. } => sessions.iter().find(|row| {
                row.session_id == target.session_id
                    && row.endpoint.as_ref() == Some(&target.endpoint)
            }),
            _ => None,
        };
        let machine = row.and_then(|row| {
            self.selection
                .machines
                .as_ref()?
                .iter()
                .find(|m| m.machine_id == row.machine_id)
        });
        crate::client_selection::machine_name(machine, row)
    }
}
