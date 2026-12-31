//! Only the model commit can send a complete settings change to the Router.
use crate::{
    SwitchboardTransport,
    client_catalog::denied,
    client_selection::{endpoint_program, mode_id, program},
    opencode_route_table::{json_response, switch_agent, switch_model},
    opencode_transport::{Reply, Screen},
};
use agentstudio_gateway_contract::session_commands_ext_wire::{
    ClientTool,
    client::{ActionAvailability, ActionReason, ClientSetting, SettingReason, SettingsChange},
};
use agstui_projection::router_reason_words as words;
use serde::Deserialize;
use serde_json::Value;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Mode {
    agent: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    model: adapter_api::generated::ModelRef,
}

impl Screen {
    // Creation already applied this selection. A subsequent catalog cannot
    // revalidate it, but a new picker edit must still reach the settings path.
    fn matches_start_echo(&self, id: &str, real: &str, body: &[u8], agent: bool) -> bool {
        let selection = &self.selection;
        let Some((alias, target)) = &selection.alias else {
            return false;
        };
        let Some(input) = selection
            .attempt
            .as_ref()
            .filter(|attempt| attempt.created.as_ref() == Some(target))
            .and_then(|attempt| attempt.setup_echo.as_ref())
        else {
            return false;
        };
        if id != alias
            || input.id != id
            || target.session_id != real
            || self.focused.as_ref() != Some(target)
            || self.pending_focus.is_some()
            || self.action_block(target).is_some()
            || selection.mode.is_some()
            || selection.model.has_pick()
            || selection.effort.has_pick()
            || selection.change.is_some()
            || selection.confirmations.contains_key(target)
        {
            return false;
        }
        if agent {
            serde_json::from_slice::<Mode>(body).is_ok_and(|m| m.agent == input.agent)
        } else {
            serde_json::from_slice::<Selection>(body).is_ok_and(|s| s.model == input.model)
        }
    }
}

impl SwitchboardTransport {
    /// Compare the list behind all three host reads with the one still
    /// serving Home when their completion reaches the UI thread.
    pub fn watch_home_list(&self) -> impl Fn(&Self) -> bool + use<> {
        let started = self
            .lock()
            .selection
            .home
            .as_ref()
            .map(|c| c.result.clone());
        move |source| {
            let screen = source.lock();
            started.as_ref().is_some_and(|prior| {
                screen
                    .selection
                    .home
                    .as_ref()
                    .is_none_or(|now| !std::sync::Arc::ptr_eq(prior, &now.result))
            })
        }
    }
    pub fn pick_mode(&self, session: &str, label: &str) {
        let mut screen = self.lock();
        if let Some(target) = screen
            .focused
            .clone()
            .filter(|t| t.session_id == screen.selection.resolve(session))
        {
            screen.selection.mode = Some((target, label.into()));
        }
    }

    pub fn reset_home_choice(&self, program: &str) -> Option<String> {
        self.lock()
            .selection
            .home_choices
            .remove(program)?
            .model
            .map(|model| model.name)
    }

    pub fn pick_model(&self, session: Option<&str>, program: &str, model: &str, name: &str) {
        let mut screen = self.lock();
        if let Some(id) = session {
            if screen
                .focused
                .as_ref()
                .is_some_and(|t| t.session_id == screen.selection.resolve(id))
            {
                screen.selection.model.pick(model);
            }
        } else {
            let choice = screen
                .selection
                .home_choices
                .entry(program.into())
                .or_default();
            choice.model = Some(crate::model_draft::HomeModel {
                id: model.into(),
                name: name.into(),
            });
        }
    }

    pub fn pick_effort(&self, session: Option<&str>, program: &str, effort: Option<&str>) {
        let mut screen = self.lock();
        let effort = effort.unwrap_or("default");
        if let Some(id) = session {
            if screen
                .focused
                .as_ref()
                .is_some_and(|t| t.session_id == screen.selection.resolve(id))
            {
                screen.selection.effort.pick(effort);
            }
        } else {
            screen
                .selection
                .home_choices
                .entry(program.into())
                .or_default()
                .effort = Some(effort.into());
        }
    }

    pub fn home_choice(&self, program: &str) -> Option<(Option<String>, Option<String>)> {
        let screen = self.lock();
        let choice = screen.selection.home_choices.get(program)?;
        Some((
            choice.model.as_ref().map(|model| model.id.clone()),
            choice.effort.clone(),
        ))
    }
    /// Reconcile the local model with the latest report before applying effort.
    pub fn composer_model(
        &self,
        id: &str,
        provider: &str,
        _agent: &str,
        model: &str,
    ) -> Option<String> {
        let screen = self.lock();
        let target = screen.focused.clone()?;
        let selection = &screen.selection;
        if selection.resolve(id) != target.session_id {
            return None;
        }
        let (_, caps) = selection.current.as_ref().filter(|(t, _)| t == &target)?;
        let current = caps.current.model.as_deref();
        if provider != program(caps.agent_program).0 {
            return None;
        }
        let available = |id: &str| {
            caps.models.iter().any(|m| m.id == id)
                || (current == Some(id) && !id.is_empty() && id != "default")
        };
        let show = selection.model.display(current, available)?;
        (show != model && available(show)).then(|| show.to_owned())
    }

    /// Return the variant to show. Ignore notifications from any other
    /// session or a catalog still being replaced.
    pub fn draft_variant(
        &self,
        id: &str,
        provider: &str,
        model: &str,
        _agent: &str,
        offered: &[String],
        variant: Option<&str>,
    ) -> Option<String> {
        let screen = self.lock();
        let real = screen.selection.resolve(id);
        let focused = screen.focused.clone();
        let selection = &screen.selection;
        let Some((_, caps)) = selection.current.as_ref().filter(|(target, caps)| {
            target.session_id == real
                && Some(target) == focused.as_ref()
                && program(caps.agent_program).0 == provider
                && (caps
                    .models
                    .iter()
                    .any(|m| m.id == model && m.efforts == offered)
                    || (caps.current.model.as_deref() == Some(model)
                        && crate::client_selection::offered_efforts_for_reported_model(
                            &caps.models,
                            &caps.current,
                        ) == offered))
        }) else {
            return variant.map(str::to_owned);
        };
        selection
            .effort
            .display(offered, caps.current.effort.as_deref())
    }

    async fn change_model_or_effort(
        &self,
        target: &agentstudio_gateway_contract::session_contract::SessionRef,
        call: ClientTool,
    ) -> Result<SettingsChange, String> {
        let owner = self.clone();
        let mac = self.session_mac(target);
        let mut reply =
            Box::pin(async move { owner.router_tool::<SettingsChange>(call, &mac).await });
        let until = self
            .clock
            .sleep_until(self.clock.now().after(std::time::Duration::from_secs(15)));
        let owner = self.clone();
        let chat = target.clone();
        let refresh = async move {
            let revision = {
                let mut state = owner.lock();
                if state.focused.as_ref() != Some(&chat) {
                    return;
                }
                state.selection.choices_read = Default::default();
                state.focus_revision.clone()
            };
            owner.return_choices(chat, revision).await;
        };
        tokio::select! {biased;
            result=&mut reply=>{
                if result.is_err(){tokio::spawn(refresh);}
                result
            }
            ()=until=>{
                tokio::spawn(async move{
                    let _=reply.await;
                    refresh.await;
                });
                Err(words::setting(SettingReason::NotKnown,""))
            }
        }
    }

    pub(crate) async fn set_selection(
        &self,
        requested_id: &str,
        body: &[u8],
        agent: bool,
    ) -> Reply {
        let id = self.admission_id(requested_id);
        let result = self.apply_selection(&id, requested_id, body, agent).await;
        if result.is_err() {
            let mut screen = self.lock();
            if screen
                .focused
                .as_ref()
                .is_some_and(|t| t.session_id == screen.selection.resolve(&id))
            {
                screen.selection.restore_selection = screen.focused.clone();
                screen.selection.mode = None;
                screen.selection.effort = Default::default();
                screen.selection.model = Default::default();
            }
            screen
                .selection
                .files
                .draft
                .take_if(|draft| draft.session == id);
        }
        result
    }
    async fn apply_selection(
        &self,
        id: &str,
        requested_id: &str,
        body: &[u8],
        agent: bool,
    ) -> Reply {
        if !agent {
            self.await_confirmation(id)
                .await
                .map_err(|reason| denied(&reason))?;
        }
        let unchanged = || json_response(204, Value::Null);
        let (target, caps, mode, model, effort) = {
            let mut screen = self.lock();
            let real = screen.selection.resolve(id);
            screen
                .selection
                .restore_selection
                .take_if(|selection| selection.session_id == real);
            if let Some(reason) = screen
                .focused
                .as_ref()
                .filter(|t| t.session_id == real)
                .and_then(|t| screen.selection.send_block(t))
            {
                return Err(denied(reason));
            }
            if screen.matches_start_echo(requested_id, &real, body, agent) {
                return Ok(unchanged());
            }
            let Some((target, caps)) = screen
                .selection
                .current
                .clone()
                .filter(|(t, _)| t.session_id == real && screen.focused.as_ref() == Some(t))
            else {
                if let Some(program_id) = screen
                    .focused
                    .as_ref()
                    .filter(|t| t.session_id == real)
                    .and_then(|t| endpoint_program(&t.endpoint))
                {
                    let unchanged_choice = if agent {
                        serde_json::from_slice::<Mode>(body)
                            .is_ok_and(|m| m.agent == program(program_id).1)
                    } else {
                        serde_json::from_slice::<Selection>(body).is_ok_and(|s| {
                            s.model.provider_id.as_str() == program(program_id).0
                                && s.model.id == "default"
                                && s.model.variant.is_none()
                        })
                    };
                    if unchanged_choice {
                        return Ok(unchanged());
                    }
                }
                return Ok(if agent {
                    switch_agent(body)
                } else {
                    switch_model(body)
                });
            };
            let unknown = matches!(
                screen.selection.confirmations.get(&target),
                Some(crate::mode_change::Confirmation::Unknown(_))
            );
            let picked = screen
                .selection
                .mode
                .as_ref()
                .filter(|(t, _)| t == &target)
                .map(|(_, label)| label.as_str());
            let resolve = |label: &str| {
                let mode = mode_id(
                    label,
                    caps.agent_program,
                    &caps.modes,
                    caps.current.mode.as_deref(),
                )
                .filter(|id| {
                    picked.is_none() || *id == "auto" || caps.modes.iter().any(|m| m.id == *id)
                })
                .ok_or_else(|| {
                    let reason = words::setting(SettingReason::NotOffered, "");
                    denied(&format!("Failed to switch agent: {reason}"))
                })?;
                if crate::client_selection::needs_approval(caps.agent_program, mode)
                    && (unknown || caps.current.mode.as_deref() != Some(mode))
                {
                    return Err(denied(&words::setting(SettingReason::NeedsApproval, "")));
                }
                Ok(mode.to_owned())
            };
            // OpenCode can echo a stale label or skip /agent altogether.
            // Validate the echo, but only a person's pick can change the mode.
            if agent {
                let requested = serde_json::from_slice::<Mode>(body)
                    .map_err(|_| denied("Failed to switch agent: Choose an agent."))?;
                if picked.is_some_and(|label| label != requested.agent) {
                    return Err(denied(&words::setting(SettingReason::NotOffered, "")));
                }
                // A restored footer has no live mode. Its display-only agent
                // echo must not select a mode or block a real model pick.
                if picked.is_none()
                    && screen.selection.stale_report()
                    && screen.selection.last_known.contains_key(&target)
                    && requested.agent == program(caps.agent_program).1
                {
                    return Ok(unchanged());
                }
                if !unknown || picked.is_some() {
                    resolve(&requested.agent)?;
                }
                return Ok(unchanged());
            }
            let mode = picked
                .map(resolve)
                .transpose()?
                .filter(|m| unknown || m != caps.current.mode.as_deref().unwrap_or("auto"));
            screen.selection.mode = None;
            let request = serde_json::from_slice::<Selection>(body)
                .map_err(|_| denied("Choose a model."))?
                .model;
            if request.provider_id.as_str() != program(caps.agent_program).0 {
                return Err(denied("Choose a model from this session's agent."));
            }
            let effort = screen.selection.effort.take_change(&caps, &request);
            let model = screen
                .selection
                .model
                .take_change(&request.id, caps.current.model.as_deref());
            if screen.selection.choices.state()
                == agstui_driving_core::session_choices::SessionChoicesState::NotLoadedFallback
                && model
                    .as_ref()
                    .is_some_and(|id| !caps.models.iter().any(|m| &m.id == id))
            {
                return Err(denied(&words::setting(SettingReason::NotOffered, "")));
            }
            if model.is_none() && mode.is_none() && effort.is_none() {
                return Ok(unchanged());
            }
            (target, caps, mode, model, effort)
        };
        let (_, name) = program(caps.agent_program);
        if self.lock().is_archived(&target) {
            return Err(denied(words::ARCHIVED));
        }
        if let ActionAvailability::No(reason) = caps.can.change_settings
            && reason != ActionReason::NotLoaded
        {
            return Err(denied(&words::action(reason, name)));
        }
        let changing_mode = mode.is_some();
        let call = ClientTool::SessionSettingsChange {
            target: target.clone(),
            model,
            effort,
            mode,
        };
        let reply: SettingsChange = if changing_mode {
            self.change_mode(&target, call).await
        } else {
            self.change_model_or_effort(&target, call).await
        }
        .map_err(|reason| denied(&reason))?;
        let mut updated = caps;
        updated.current = reply.current;
        {
            let mut screen = self.lock();
            if screen.focused.as_ref() != Some(&target) {
                return Err(denied(
                    "The session changed meanwhile. Look at it, then try again.",
                ));
            }
            screen.selection.choices_read = Default::default();
            self.install_choices(&mut screen, &target, updated.clone(), true);
        }
        self.invalidate_lists();
        self.notify_change();
        if let Some(refusal) = reply.refused {
            let old = match refusal.setting {
                ClientSetting::Model => updated
                    .models
                    .iter()
                    .find(|m| Some(&m.id) == updated.current.model.as_ref())
                    .map(|m| m.name.clone()),
                ClientSetting::Mode => updated
                    .modes
                    .iter()
                    .find(|m| Some(&m.id) == updated.current.mode.as_ref())
                    .map(|m| m.name.clone()),
                ClientSetting::Effort => updated.current.effort,
            };
            if !changing_mode && refusal.reason == SettingReason::NotOffered {
                self.refresh_choices(target, true).await;
            }
            return Err(denied(&words::setting(
                refusal.reason,
                old.as_deref().unwrap_or_default(),
            )));
        }
        if changing_mode {
            // The new mode can change the provider's model. A slow follow-up
            // read must not hold the prompt for the full metadata budget.
            let refresh = self.refresh_choices(target, true);
            let until = self
                .clock
                .sleep_until(self.clock.now().after(std::time::Duration::from_secs(2)));
            tokio::select! { biased; _=refresh=>{}, _=until=>{} }
        } else {
            self.refresh_choices(target, true).await;
        }
        Ok(unchanged())
    }
}

#[cfg(test)]
#[path = "session_settings_test.rs"]
pub(crate) mod tests;
