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
        let Some(reply) = result.router_reply.as_ref() else {
            return;
        };
        let kind = reply
            .pointer("/ending/kind")
            .and_then(serde_json::Value::as_str);
        let closed = matches!(kind, Some("closed"))
            || reply
                .pointer("/ending/reason")
                .is_some_and(|r| r == "sessionClosed")
            || reply
                .pointer("/outcome/refusal")
                .is_some_and(|r| r == "sessionClosed");
        let mut screen = self.lock();
        let matching = screen.reopen_request(target) == Some(result.command_id.as_str());
        let reopened = matching
            && (kind == Some("reopened")
                || reply
                    .pointer("/outcome/standing")
                    .is_some_and(|s| s == "ended"));
        let visible = screen.focused.as_ref() == Some(target);
        if closed {
            screen.change_availability(target, agstui_projection::AvailabilityEvent::Closed);
            if visible && !screen.connection.relay_closed() {
                screen.connection.restored();
            }
            if visible {
                self.attached.send_replace(None);
            }
        } else if reopened {
            screen.change_availability(target, agstui_projection::AvailabilityEvent::Opened);
            if visible
                && !screen.connection.relay_closed()
                && !screen.is_archived(target)
                && let Some(a) = screen
                    .attachment
                    .as_mut()
                    .filter(|a| a.target == *target && !a.projection.revoked())
            {
                a.unavailable_reason = None;
                screen.connection.returning(self.clock.now_unix_ms());
                self.attached
                    .send_replace(Some((screen.generation, target.clone())));
            }
        } else if matches!(kind, Some("received" | "started" | "steered")) {
            screen.change_availability(target, agstui_projection::AvailabilityEvent::Opened);
        }
    }

    pub(crate) fn record_archive(&self, target: &SessionRef) {
        self.update_screen(|state| {
            state
                .recovery
                .recent
                .retain(|check| &check.args.target != target);
            if state.recovery.worker {
                state.recovery.changed.notify_one();
            }
            if let Ok((listed, mut row)) = self.listed_on(state, &target.session_id)
                && listed == *target
            {
                row.session_state = Some("ended".into());
                state.core.upsert_session(row);
                state.directory_dirty = true;
            }
            state.change_availability(target, agstui_projection::AvailabilityEvent::Archived);
            self.attached.send_if_modified(|follow| {
                follow.take_if(|(_, session)| session == target).is_some()
            });
        });
    }

    pub fn chat_closed(&self, id: &str) -> bool {
        let state = self.lock();
        state.focused.as_ref().is_some_and(|target| {
            target.session_id == id && !state.is_archived(target) && state.is_closed(target)
        })
    }
    pub fn chat_archived(&self, target: &SessionRef) -> bool {
        self.lock().is_archived(target)
    }

    pub async fn reopen_chat(&self, id: &str) -> Result<(), String> {
        match self.session_action(id, ActionRoute::Reopen, b"{}").await {
            Ok(_) => Ok(()),
            Err(error) => Err(crate::fork_question::reason(error).await),
        }
    }
}

impl crate::opencode_transport::Screen {
    pub(crate) fn reserve_reopen(
        &mut self,
        target: &SessionRef,
        command_id: &str,
    ) -> Result<(), &'static str> {
        if !self.is_closed(target) {
            return Err("This chat is already open.");
        }
        if self.connection.relay_closed() {
            return Err("The connection is lost. Open the app again.");
        }
        if self
            .reopen_request(target)
            .and_then(|id| self.core.commands().get(id))
            .is_some_and(|cmd| {
                matches!(
                    cmd.lifecycle,
                    agstui_driving_core::CommandLifecycle::Submitting
                ) || crate::prompt_recovery::uncertain(cmd)
            })
        {
            return Err("Still checking whether this chat reopened.");
        }
        self.change_availability(
            target,
            agstui_projection::AvailabilityEvent::Reopen(command_id.into()),
        );
        Ok(())
    }
}
