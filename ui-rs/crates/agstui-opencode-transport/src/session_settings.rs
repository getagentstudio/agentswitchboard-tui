//! OpenCode commits mode first, then model before every send. Only the second
//! step can send a complete settings change to the Router.
use crate::{
    SwitchboardTransport,
    client_catalog::denied,
    client_selection::{program, selection},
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
        let unchanged = || json_response(204, Value::Null);
        let (target, caps, requested_mode) = {
            let mut screen = self.lock();
            let real = screen.selection.resolve(id);
            let Some((target, caps)) = screen
                .selection
                .current
                .clone()
                .filter(|(t, _)| t.session_id == real && screen.focused.as_ref() == Some(t))
            else {
                return Ok(if agent {
                    switch_agent(body)
                } else {
                    switch_model(body)
                });
            };
            if agent {
                let requested =
                    serde_json::from_slice::<Mode>(body).map_err(|_| denied("Choose an agent."))?;
                let (id, mode) = requested
                    .agent
                    .split_once('/')
                    .ok_or_else(|| denied("Choose an agent."))?;
                if id != program(caps.agent_program).0 {
                    return Err(denied("Choose this session's agent."));
                }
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
        let mode =
            requested_mode.filter(|m| m != "default" && Some(m) != caps.current.mode.as_ref());
        let model = (request.id != "default" && caps.current.model.as_ref() != Some(&request.id))
            .then_some(request.id);
        let effort = request
            .variant
            .filter(|e| Some(e) != caps.current.effort.as_ref() || model.is_some());
        if model.is_none() && mode.is_none() && effort.is_none() {
            return Ok(unchanged());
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
        let reply: SettingsChange = match self.router_tool(call, "this Mac").await {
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
                ClientSetting::Model => updated.current.model,
                ClientSetting::Mode => updated.current.mode,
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
    fn publish_selection(
        &self,
        id: &str,
        caps: &agentstudio_gateway_contract::session_commands_ext_wire::SessionCapabilities,
    ) {
        let (agent, model) = selection(caps.agent_program, &caps.current);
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
mod tests;
