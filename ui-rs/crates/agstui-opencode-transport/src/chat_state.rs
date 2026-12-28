//! A directory entry can establish archive, but only a Router reply establishes close.
use crate::{SwitchboardTransport, opencode_route_table::ActionRoute};
use agentstudio_gateway_contract::{
    session_command_wire::{SessionCommandOutcome, SessionCommandResult},
    session_contract::SessionRef,
};

impl SwitchboardTransport {
    pub(crate) fn learn_chat_state(&self, target: &SessionRef, result: &SessionCommandResult) {
        if !matches!(result.outcome, SessionCommandOutcome::OnRecord { .. }) {
            return;
        }
        let Some(ending) = result
            .router_reply
            .as_ref()
            .and_then(|reply| reply.get("ending"))
        else {
            return;
        };
        match ending.get("kind").and_then(serde_json::Value::as_str) {
            Some("closed") => {
                self.lock().closed.insert(target.clone());
            }
            Some("refused")
                if ending.get("reason").and_then(serde_json::Value::as_str)
                    == Some("sessionClosed") =>
            {
                self.lock().closed.insert(target.clone());
            }
            Some("reopened" | "received" | "started" | "steered" | "archived") => {
                self.lock().closed.remove(target);
            }
            _ => {}
        }
    }
    pub fn chat_closed(&self, id: &str) -> bool {
        let state = self.lock();
        state.focused.as_ref().is_some_and(|target| {
            target.session_id == id
                && !state.archived.contains(target)
                && state.closed.contains(target)
        })
    }
    pub fn chat_archived(&self, target: &SessionRef) -> bool {
        self.lock().archived.contains(target)
    }

    pub async fn reopen_chat(&self, id: &str) -> Result<(), String> {
        match self.session_action(id, ActionRoute::Reopen, b"{}").await {
            Ok(_) => Ok(()),
            Err(error) => Err(crate::fork_question::reason(error).await),
        }
    }
}
