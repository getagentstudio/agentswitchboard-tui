//! OpenCode commits mode first, then model before every send. Only the second
//! step can send a complete settings change to the Router.
use crate::{
    SwitchboardTransport,
    client_catalog::denied,
    client_selection::{endpoint_program, mode_id, program, selection},
    opencode_route_table::{json_response, switch_agent, switch_model},
    opencode_transport::Reply,
};
use agentstudio_gateway_contract::session_commands_ext_wire::{
    ClientTool,
    client::{ActionAvailability, ActionReason, ClientSetting, SettingReason, SettingsChange},
};
use agstui_projection::router_reason_words as words;
use serde::Deserialize;
use serde_json::{Value, json};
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
impl SwitchboardTransport {
    pub(crate) async fn set_selection(&self, id: &str, body: &[u8], agent: bool) -> Reply {
        let result = self.apply_selection(id, body, agent).await;
        if result.is_err() {
            self.lock()
                .selection
                .files
                .draft
                .take_if(|draft| draft.session == id);
        }
        result
    }
    async fn apply_selection(&self, id: &str, body: &[u8], agent: bool) -> Reply {
        let unchanged = || json_response(204, Value::Null);
        let (target, caps, requested_mode) = {
            let mut screen = self.lock();
            let real = screen.selection.resolve(id);
            if let Some(reason) = screen
                .focused
                .as_ref()
                .filter(|t| t.session_id == real)
                .and_then(|t| screen.selection.send_block(t))
            {
                return Err(denied(reason));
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
            if agent {
                let requested = serde_json::from_slice::<Mode>(body)
                    .map_err(|_| denied("Failed to switch agent: Choose an agent."))?;
                let mode = mode_id(
                    &requested.agent,
                    caps.agent_program,
                    &caps.modes,
                    caps.current.mode.as_deref(),
                )
                .ok_or_else(|| {
                    let reason = words::setting(SettingReason::NotOffered, "");
                    denied(&format!("Failed to switch agent: {reason}"))
                })?;
                screen.selection.mode = Some((target, mode.to_owned()));
                return Ok(unchanged());
            }
            let mode = screen
                .selection
                .mode
                .take()
                .filter(|(t, _)| t == &target)
                .map(|(_, m)| m);
            (target, caps, mode)
        };
        let request = serde_json::from_slice::<Selection>(body)
            .map_err(|_| denied("Choose a model."))?
            .model;
        let (provider, name) = program(caps.agent_program);
        if request.provider_id.as_str() != provider {
            return Err(denied("Choose a model from this session's agent."));
        }
        let mode = requested_mode.filter(|m| m != caps.current.mode.as_deref().unwrap_or("auto"));
        // Only a model that offers Default can turn OpenCode's empty
        // variant into a settings change.
        let default_effort = caps
            .current
            .effort
            .as_deref()
            .is_some_and(|old| old != "default")
            && caps
                .models
                .iter()
                .any(|m| m.id == request.id && m.efforts.iter().any(|e| e == "default"));
        let model = (request.id != "default" && caps.current.model.as_ref() != Some(&request.id))
            .then_some(request.id);
        let effort = request
            .variant
            .or_else(|| default_effort.then(|| "default".to_owned()))
            .filter(|e| Some(e) != caps.current.effort.as_ref() || model.is_some());
        if model.is_none() && mode.is_none() && effort.is_none() {
            return Ok(unchanged());
        }
        if self.lock().archived.contains(&target) {
            self.publish_selection(id, &caps);
            return Err(denied(words::ARCHIVED));
        }
        if let ActionAvailability::No(reason) = caps.can.change_settings
            && reason != ActionReason::NotLoaded
        {
            self.publish_selection(id, &caps);
            return Err(denied(&words::action(reason, name)));
        }
        let call = ClientTool::SessionSettingsChange {
            target: target.clone(),
            model,
            effort,
            mode,
        };
        let reply: SettingsChange = match self.router_tool(call, &self.session_mac(&target)).await {
            Ok(reply) => reply,
            Err(reason) => {
                self.publish_selection(id, &caps);
                return Err(denied(&reason));
            }
        };
        let mut updated = caps;
        updated.current = reply.current;
        {
            let mut screen = self.lock();
            if screen.focused.as_ref() != Some(&target) {
                return Err(denied(
                    "The session changed meanwhile. Look at it, then try again.",
                ));
            }
            screen.selection.current = Some((target.clone(), updated.clone()));
        }
        self.publish_selection(id, &updated);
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
            if refusal.reason == SettingReason::NotOffered {
                self.refresh_choices(target, true).await;
            }
            return Err(denied(&words::setting(
                refusal.reason,
                old.as_deref().unwrap_or_default(),
            )));
        }
        self.refresh_choices(target, true).await;
        Ok(unchanged())
    }
    pub(crate) async fn refresh_turn_choices(
        &self,
        target: agentstudio_gateway_contract::session_contract::SessionRef,
    ) {
        let before = self.lock().selection.current.clone();
        self.refresh_choices(target.clone(), false).await;
        let after = self.lock().selection.current.clone();
        if before != after
            && let Some((session, caps)) = after
            && session == target
        {
            self.publish_selection(&target.session_id, &caps);
            self.invalidate_lists();
            self.notify_change();
        }
    }

    pub(crate) fn publish_selection(
        &self,
        id: &str,
        caps: &agentstudio_gateway_contract::session_commands_ext_wire::SessionCapabilities,
    ) {
        let (agent, model) = selection(caps);
        self.emit(
            "session.agent.selected",
            json!({"sessionID":id,"agent":agent}),
        );
        self.emit(
            "session.model.selected",
            json!({"sessionID":id,"model":model}),
        );
    }
}

#[cfg(test)]
#[path = "session_settings_test.rs"]
pub(crate) mod tests;
