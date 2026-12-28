use crate::SwitchboardPluginState;
use agentstudio_gateway_contract::session_command_wire::SessionCommandOutcome as Outcome;
use agstui_driving_core::{CommandKind, CommandLifecycle as Life, TrackedCommand};

fn recorded_pull_back(command: &TrackedCommand) -> Option<&str> {
    if command.kind != CommandKind::PullBack
        || !matches!(command.lifecycle, Life::Wire(Outcome::OnRecord { .. }))
    {
        return None;
    }
    // A recorded refusal is also OnRecord.
    if let Some(reply) = &command.router_reply {
        let ending = reply.get("ending")?;
        if ending.get("kind")?.as_str()? != "queueChanged"
            || ending.pointer("/change/kind")?.as_str()? != "pulledBack"
        {
            return None;
        }
    }
    Some(&command.command_id)
}

pub(crate) fn confirmed_pulled_back(command: &TrackedCommand) -> Option<(&str, &str)> {
    let text = command.returned_text.as_deref()?;
    command.router_reply.as_ref()?;
    Some((recorded_pull_back(command)?, text))
}

pub(crate) fn confirmed_pulled_back_without_text(command: &TrackedCommand) -> Option<&str> {
    if command.kind != CommandKind::PullBack
        || !matches!(command.lifecycle, Life::Wire(Outcome::OnRecord { .. }))
        || command.returned_text.is_some()
    {
        return None;
    }
    let reply = command.router_reply.as_ref()?;
    let pulled_back_submit = reply.pointer("/ending/kind").and_then(|v| v.as_str())
        == Some("queueChanged")
        && reply
            .pointer("/ending/change/kind")
            .and_then(|v| v.as_str())
            == Some("pulledBack");
    let ended_status = reply.get("kind").and_then(|v| v.as_str()) == Some("answered")
        && reply.pointer("/outcome/kind").and_then(|v| v.as_str()) == Some("onRecord")
        && reply.pointer("/outcome/standing").and_then(|v| v.as_str()) == Some("ended");
    (pulled_back_submit || ended_status).then_some(command.command_id.as_str())
}

// Fetch, wake and manual restore compete for one claim. Drop the lock before calling the host.
pub(crate) fn claim_pull_back(state: &SwitchboardPluginState, command_id: &str) -> bool {
    state
        .interaction()
        .restored_pull_backs
        .insert(command_id.to_owned())
}
