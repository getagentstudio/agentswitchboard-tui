//! Central owns creation. Keep its operation id until the result is known.
//! The client creates an optimistic record before its first POST completes.
use crate::{
    SwitchboardTransport,
    client_catalog::denied,
    client_selection::{ProvisionalTab, StartAttempt, StartInput, mode_id, program},
    opencode_route_table::json_response,
    opencode_transport::{FocusNavigation, Reply},
};
use agentstudio_gateway_contract::session_commands_ext_wire::{
    SessionAgentProgram, SessionCreateAccess, SessionCreateArguments, SessionCreateReply,
    client::{AgentProgram, StartOptions},
};
use agentstudio_gateway_contract::session_contract::EndpointRef;
use agstui_driving_core::{METADATA_CALL_BUDGET, run_with_budget};
use agstui_projection::router_reason_words as words;
use serde::Deserialize;
use serde_json::json;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FolderChoice {
    workspace: String,
    folder: Option<String>,
}
impl SwitchboardTransport {
    // A refused start has no retry operation, but its provisional tab
    // can still close after the POST returned.
    pub fn failed_start(&self, id: &str) -> bool {
        matches!(&self.lock().selection.provisional, Some(ProvisionalTab::Failed(alias)) if alias == id)
    }
    pub fn take_failed_start(&self, id: &str) -> bool {
        self.lock()
            .selection
            .provisional
            .take_if(|tab| matches!(tab, ProvisionalTab::Failed(alias) if alias==id))
            .is_some()
    }

    pub fn is_starting(&self, id: &str) -> bool {
        let screen = self.lock();
        screen.selection.pending_start() == Some(id)
            || screen
                .selection
                .alias
                .as_ref()
                .is_some_and(|(local, _)| local == id)
    }
    pub fn real_id(&self, id: &str) -> Option<String> {
        let state = self.lock();
        if state.selection.pending_start() == Some(id)
            || (id.starts_with("ses_")
                && id.len() == 30
                && state
                    .selection
                    .alias
                    .as_ref()
                    .is_none_or(|(local, _)| local != id)
                && self.listed_on(&state, id).is_err())
        {
            return None;
        }
        Some(state.selection.resolve(id))
    }
    pub fn begin_focus_navigation(&self, id: &str) -> FocusNavigation {
        self.reserve_focus(&mut self.lock(), id)
    }
    // A person opening the real session ends the Home retry. The automatic
    // focus needed to send the first prompt bypasses this step.
    pub async fn open_session_with_reason(
        &self,
        id: &str,
        navigation: FocusNavigation,
    ) -> Result<(), String> {
        self.focus_with_navigation_reason(id, navigation).await?;
        // A deliberate reopen can discover that Codex has connected since
        // the previous probe. Blocked actions never start probes themselves.
        if self.codex_disconnected(id) {
            self.lock().selection.codex_probe = Default::default();
        }
        self.complete_navigation(id);
        Ok(())
    }

    pub async fn open_session_with_navigation(
        &self,
        id: &str,
        navigation: FocusNavigation,
    ) -> bool {
        self.open_session_with_reason(id, navigation).await.is_ok()
    }

    pub fn has_home_retry(&self) -> bool {
        self.lock().selection.attempt.is_some()
    }

    pub fn abandon_home_draft(&self) {
        let mut state = self.lock();
        if state.focused.is_some() || state.selection.pending_start().is_some() {
            return;
        }
        if let Some(start) = state
            .selection
            .attempt
            .take_if(|start| start.created.is_some())
            && let Some(created) = start.created
            && state
                .selection
                .alias
                .as_ref()
                .is_some_and(|(_, target)| target == &created)
        {
            state.selection.alias = None;
        }
    }

    pub fn complete_navigation(&self, id: &str) -> bool {
        let mut state = self.lock();
        if state
            .selection
            .alias
            .as_ref()
            .is_some_and(|(_, real)| real.session_id == id)
            && let Some((alias, target)) = state.selection.alias.take()
        {
            state.selection.finish_start_for(&target);
            if state.focused.as_ref() == Some(&target) {
                state.selection.admission_alias = Some((alias.clone(), target));
            }
            state
                .selection
                .provisional
                .take_if(|tab| matches!(tab, ProvisionalTab::AwaitingEvents(_)));
            drop(state);
            self.emit("session.deleted", json!({"sessionID":alias}));
            return true;
        }
        false
    }
    pub(crate) async fn folders(&self, body: &[u8]) -> Reply {
        let home = self
            .home_context()
            .ok_or_else(|| denied("Choose a Mac first."))?;
        let workspace = if body.is_empty() {
            home.workspace.clone()
        } else {
            let input: FolderChoice =
                serde_json::from_slice(body).map_err(|_| denied("Choose a workspace."))?;
            if !home.workspaces.contains(&input.workspace) {
                return Err(denied("Choose a workspace."));
            }
            if let Some(folder) = input.folder {
                self.choose_folder(input.workspace, folder)
                    .map_err(denied)?;
                return Ok(json_response(200, json!({"saved":true})));
            }
            Some(input.workspace)
        };
        let options = if let Some(workspace) = &workspace {
            Some(
                self.start_options(&home, workspace)
                    .await
                    .map_err(|reason| denied(&reason))?,
            )
        } else {
            None
        };
        let choices: Vec<_> = home
            .workspaces
            .iter()
            .map(|id| json!({"workspaceId":id,"name":self.workspace_name(id)}))
            .collect();
        Ok(json_response(
            200,
            json!({"workspace":workspace,"workspaces":choices,"folders":options.map(|o|o.folders),"current":home.folder}),
        ))
    }
    pub(crate) async fn start_session(&self, body: &[u8]) -> Reply {
        let input: StartInput =
            serde_json::from_slice(body).map_err(|_| denied("Choose an agent and model."))?;
        if input.id.is_empty()
            || input.id.contains(['/', '?', '#', '%'])
            || self.listed(&input.id).is_ok()
        {
            return Err(denied("Invalid session ID."));
        }
        let _guard = self.start_lock.lock().await;
        {
            let mut state = self.lock();
            if let Some(attempt) = &mut state.selection.attempt {
                attempt.setup_echo = None;
            }
            state.selection.provisional = Some(ProvisionalTab::Starting(input.id.clone()));
        }
        let mut result = self.begin_start(&input).await;
        let returned = {
            let mut state = self.lock();
            let destination = state
                .selection
                .alias
                .as_ref()
                .filter(|(alias, _)| {
                    alias == &input.id
                        && result.is_ok()
                        && matches!(
                            state.selection.provisional,
                            Some(ProvisionalTab::Starting(_))
                        )
                })
                .map(|(_, target)| target.clone());
            state
                .core
                .writing_mut()
                .resolve_provisional(&input.id, destination.as_ref());
            let selection = &mut state.selection;
            match selection.provisional.take() {
                Some(ProvisionalTab::Returning(_)) => selection
                    .alias
                    .take_if(|(alias, _)| alias == &input.id)
                    .map(|(_, target)| {
                        selection.finish_start_for(&target);
                        target
                    }),
                Some(ProvisionalTab::Starting(id)) if result.is_err() => {
                    selection.provisional = Some(ProvisionalTab::Failed(id));
                    None
                }
                Some(ProvisionalTab::Starting(_)) => {
                    if let Some(target) = destination
                        && let Some(attempt) = &mut selection.attempt
                        && attempt.created.as_ref() == Some(&target)
                    {
                        attempt.setup_echo = Some(input);
                    }
                    None
                }
                _ => None,
            }
        };
        // Creation succeeded, but its first prompt requires foreground focus.
        // Publish the real row without start.ready. The host restores the draft.
        if let Some(target) = returned {
            if let Some(created) = self.created_notice(&self.lock(), &target) {
                let _ = self.events.send(created);
            }
            result = Err(denied(&Self::returned_start_notice()));
        }
        self.focus_changed.notify_waiters();
        self.notify_change();
        result
    }
    async fn begin_start(&self, input: &StartInput) -> Reply {
        let shown = self
            .home_target()
            .ok_or_else(|| denied("Choose a Mac first."))?;
        let home = self
            .home_context()
            .filter(|home| {
                home.machine == shown.machine
                    && home.endpoint == shown.endpoint
                    && home.workspace == shown.workspace
            })
            .ok_or_else(|| denied("The destination changed. Choose again."))?;
        let workspace = shown
            .workspace
            .ok_or_else(|| denied("Choose a workspace with /projects."))?;
        let options = tokio::select! {
            () = self.home_list_deadline() => return Err(denied(crate::READ_FAILED)),
            result = self.start_options(&home, &workspace) => result.map_err(|reason| denied(&reason))?,
        };
        let args = self.start_request(input, home.machine, workspace, shown.folder, &options)?;
        // A refused first upload sends the draft back to Home. Only an
        // unanswered creation needs to be replayed with the same operation id.
        let known = self
            .lock()
            .selection
            .attempt
            .as_ref()
            .and_then(|a| a.created.clone());
        let target = if let Some(target) = known {
            target
        } else {
            let response = run_with_budget(
                self.clock.as_ref(),
                METADATA_CALL_BUDGET,
                self.backend.create_session(args.clone()),
            )
            .await;
            let target = match response {
                Ok(SessionCreateReply::Created { target, .. }) => target,
                Err(_) | Ok(SessionCreateReply::NotKnown) => {
                    return Err(denied(words::START_UNKNOWN));
                }
                Ok(SessionCreateReply::Refused { reason, .. }) => {
                    self.lock().selection.attempt = None;
                    return Err(denied(&words::start(reason, &home.label)));
                }
            };
            if target.endpoint != args.endpoint || !target.is_valid() {
                return Err(denied(words::START_UNKNOWN));
            }
            if let Some(attempt) = &mut self.lock().selection.attempt {
                attempt.created = Some(target.clone());
            }
            target
        };
        {
            let mut state = self.lock();
            state.selection.alias = Some((input.id.clone(), target.clone()));
        }
        let id = &target.session_id;
        self.insert_session(
            agentstudio_gateway_contract::session_list_wire::ListedSession {
                machine_id: args.target_machine_id,
                workspace_id: args.workspace_id,
                session_id: id.clone(),
                endpoint: Some(target.endpoint.clone()),
                title: String::new(),
                session_state: None,
                registered_at_ms: None,
                machine_label: None,
            },
        );
        if !self.listed(id).is_ok_and(|(listed, _)| listed == target) {
            return Err(denied(words::START_UNKNOWN));
        }
        // Reserve under the same lock as show_home. A later return to Home
        // invalidates this reservation even if the focus RPC is outstanding.
        let navigation = {
            let mut state = self.lock();
            if !matches!(
                state.selection.provisional,
                Some(ProvisionalTab::Starting(_))
            ) {
                return Err(denied(&Self::returned_start_notice()));
            }
            self.reserve_focus(&mut state, id)
        };
        if !self.focus_with_navigation(id, navigation).await {
            return Err(denied(words::START_UNKNOWN));
        }
        self.load_focused_choices(id).await;
        let (_, session) = self.listed(id)?;
        let mut info = self.listed_info(&session);
        let fields = info
            .as_object_mut()
            .ok_or_else(|| denied(words::START_UNKNOWN))?;
        fields.insert("id".into(), input.id.clone().into());
        fields.insert("agent".into(), input.agent.clone().into());
        fields.insert("model".into(), json!(input.model));
        Ok(json_response(200, json!({"data":info})))
    }
    fn start_request(
        &self,
        input: &StartInput,
        machine: String,
        workspace: String,
        folder: Option<String>,
        options: &StartOptions,
    ) -> Result<SessionCreateArguments, adapter_api::transport::Response> {
        let (agent, mode) = options
            .agents
            .iter()
            .find_map(|agent| {
                mode_id(&input.agent, agent.agent_program, &agent.modes, None).map(|id| (agent, id))
            })
            .ok_or_else(|| denied("Choose an agent."))?;
        if crate::client_selection::needs_approval(agent.agent_program, mode) {
            return Err(denied("Bypass needs an approval in Switchboard."));
        }
        let selected = program(agent.agent_program).0;
        if input.model.provider_id.as_str() != selected {
            let name = [
                AgentProgram::Claude,
                AgentProgram::Codex,
                AgentProgram::Cursor,
                AgentProgram::Antigravity,
            ]
            .into_iter()
            .map(program)
            .find(|(id, _)| *id == input.model.provider_id.as_str())
            .map(|(_, name)| name)
            .ok_or_else(|| denied("Choose a model from this session's agent."))?;
            return Err(denied(&format!(
                "This model is {name}'s. Choose {name} first."
            )));
        }
        if !agent.models.is_empty() {
            let mut offered = agent
                .models
                .iter()
                .filter(|model| input.model.id == "default" || model.id == input.model.id)
                .peekable();
            if offered.peek().is_none() {
                return Err(denied("That model isn't available now. Choose again."));
            }
            if let Some(effort) = &input.model.variant
                && !offered.all(|m| m.efforts.contains(effort))
            {
                return Err(denied("That effort isn't available now. Choose again."));
            }
        }
        let program = match agent.agent_program {
            AgentProgram::Claude => SessionAgentProgram::Claude,
            AgentProgram::Cursor => SessionAgentProgram::Cursor,
            AgentProgram::Antigravity => SessionAgentProgram::Antigravity,
            AgentProgram::Codex => return Err(denied(words::CODEX_START)),
        };
        let folder = folder
            .or_else(|| options.folders.first().cloned())
            .ok_or_else(|| denied("Choose a folder with /projects."))?;
        let mut args = SessionCreateArguments {
            operation_id: String::new(),
            target_machine_id: machine,
            workspace_id: Some(workspace),
            endpoint: EndpointRef {
                service_id: agent.endpoint.service_id.clone(),
                endpoint_id: agent.endpoint.endpoint_id.clone(),
            },
            agent_program: program,
            working_directory: folder,
            access: SessionCreateAccess::WriteRestricted,
            mode: if agent.modes.is_empty() {
                "auto".into()
            } else {
                mode.to_owned()
            },
            model: (input.model.id != "default").then(|| input.model.id.clone()),
            effort: input.model.variant.clone(),
            fast: None,
            work_roots: Vec::new(),
            delegate: false,
        };
        let mut state = self.lock();
        if let Some(previous) = &state.selection.attempt {
            args.operation_id.clone_from(&previous.request.operation_id);
            if previous.request == args {
                return Ok(args);
            }
        }
        args.operation_id = self.fresh_id()?;
        state.selection.attempt = Some(StartAttempt {
            request: args.clone(),
            created: None,
            setup_echo: None,
        });
        Ok(args)
    }
    pub fn returned_start_notice() -> String {
        words::refusal("sessionStateChanged")
    }

    fn created_notice(
        &self,
        state: &crate::opencode_transport::Screen,
        target: &agentstudio_gateway_contract::session_contract::SessionRef,
    ) -> Option<bytes::Bytes> {
        let (listed, row) = self.listed_on(state, &target.session_id).ok()?;
        if listed != *target {
            return None;
        }
        let info = state.listed_info(&row);
        Some(self.event("session.created",json!({
            "sessionID":target.session_id,"projectID":info.get("projectID"),"location":info.get("location"),
            "slug":target.session_id,"title":info.get("title"),"agent":info.get("agent"),
            "model":info.get("model"),"version":"1"
        })))
    }

    pub(crate) fn announce_created(&self, alias: &str) {
        if self.complete_navigation(alias) {
            return;
        }
        let mut state = self.lock();
        let Some((_, target)) = state
            .selection
            .alias
            .as_ref()
            .filter(|(local, _)| local == alias)
        else {
            return;
        };
        let Some(created) = self.created_notice(&state, target) else {
            return;
        };
        let ready = self.event(
            "switchboard.start.ready",
            json!({"alias":alias,"sessionID":target.session_id}),
        );
        // The event request can start after the prompt succeeds. Serialize the
        // publication of both notifications with subscribe_start below.
        if self.events.send(created.clone()).is_err() || self.events.send(ready.clone()).is_err() {
            state.selection.provisional = Some(ProvisionalTab::AwaitingEvents([created, ready]));
        }
    }

    pub(crate) fn subscribe_start(
        &self,
    ) -> (
        tokio::sync::broadcast::Receiver<bytes::Bytes>,
        Option<[bytes::Bytes; 2]>,
    ) {
        let mut state = self.lock();
        let receiver = self.events.subscribe();
        let waiting = state
            .selection
            .provisional
            .take_if(|tab| matches!(tab, ProvisionalTab::AwaitingEvents(_)));
        let notices = match waiting {
            Some(ProvisionalTab::AwaitingEvents(events))
                if state
                    .selection
                    .alias
                    .as_ref()
                    .is_some_and(|(_, target)| state.focused.as_ref() == Some(target)) =>
            {
                Some(events)
            }
            _ => None,
        };
        (receiver, notices)
    }
}

#[cfg(test)]
#[path = "session_start_test.rs"]
mod tests;
