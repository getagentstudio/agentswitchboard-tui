//! Account calls share the FD 3 client-tool path and the active attachment.
use crate::SwitchboardTransport;
use agentstudio_gateway_contract::{
    session_commands_ext_wire::{
        AccountStateChangedPayload, AccountSwitchTiming, ClientTool, Routed, SessionAccountOptions,
        SessionAccountSwitchOutcome, SessionAccountSwitchState, client::ClientReply,
    },
    session_contract::SessionRef,
};
use agstui_driving_core::{
    COMMAND_CALL_BUDGET, account_switch_machine::AccountReply, run_with_budget,
};

impl SwitchboardTransport {
    pub fn account_context(&self, id: &str) -> Option<(u64, SessionRef)> {
        let screen = self.lock();
        let target = screen.focused.as_ref().filter(|t| t.session_id == id)?;
        Some((screen.generation, target.clone()))
    }
    pub fn account_request_id(&self) -> String {
        (self.next_id)()
    }
    pub fn account_now_ms(&self) -> u64 {
        self.clock.now_unix_ms()
    }
    pub fn account_event(&self, id: &str) -> Option<AccountStateChangedPayload> {
        self.versioned_account_event(id).map(|(_, payload)| payload)
    }

    pub fn account_event_revision(&self, id: &str) -> u64 {
        self.versioned_account_event(id)
            .map_or(0, |(revision, _)| revision)
    }

    /// Read the revision and its payload under the same attachment lock.
    pub fn versioned_account_event(&self, id: &str) -> Option<(u64, AccountStateChangedPayload)> {
        let screen = self.lock();
        let a = screen.attachment.as_ref()?;
        if screen.focused.as_ref() != Some(&a.target)
            || a.target.session_id != id
            || a.projection.revoked()
        {
            return None;
        }
        let p = &a.projection;
        Some((
            p.account_event_revision(),
            AccountStateChangedPayload {
                current_profile_id: p.current_account_profile_id.clone(),
                current_label: p.current_account_label.clone(),
                switch_state: p.account_switch_state.clone(),
                terminal_outcome: p.last_account_switch_outcome.clone(),
            },
        ))
    }
    pub fn account_switch_state(&self, id: &str) -> SessionAccountSwitchState {
        self.account_event(id)
            .map_or(SessionAccountSwitchState::Idle, |e| e.switch_state)
    }
    pub fn current_account_label(&self, id: &str) -> Option<String> {
        self.account_event(id)
            .and_then(|e| e.current_label)
            .or_else(|| {
                let screen = self.lock();
                let (target, caps) = screen.selection.current.as_ref()?;
                (target.session_id == id && screen.focused.as_ref() == Some(target))
                    .then(|| caps.current_account_label.clone())
                    .flatten()
            })
    }
    pub fn account_switch_supported(&self, id: &str) -> bool {
        let screen = self.lock();
        screen.selection.current.as_ref().is_some_and(|(t, c)| {
            t.session_id == id
                && screen.focused.as_ref() == Some(t)
                && c.account_switch_supported == Some(true)
        })
    }
    async fn account_call<T: serde::de::DeserializeOwned>(
        &self,
        tool: ClientTool,
    ) -> AccountReply<T> {
        let Ok(bytes) = run_with_budget(
            self.clock.as_ref(),
            COMMAND_CALL_BUDGET,
            self.backend.client_tool(tool),
        )
        .await
        else {
            return AccountReply::Uncertain;
        };
        match serde_json::from_value::<Routed<ClientReply<T>>>(bytes) {
            Ok(Routed::Older(_)) => AccountReply::OlderRouter,
            Ok(Routed::Reply(ClientReply::Answer(answer))) => AccountReply::Answer(answer),
            Ok(Routed::Reply(ClientReply::End(_))) => AccountReply::Unavailable,
            Err(_) => AccountReply::Uncertain,
        }
    }
    pub async fn account_options(&self, id: &str) -> AccountReply<Box<SessionAccountOptions>> {
        let Some((_, target)) = self.account_context(id) else {
            return AccountReply::Unavailable;
        };
        self.read_account_options(target, None)
            .await
            .unwrap_or(AccountReply::Unavailable)
    }
    /// The composer and an open picker share a single bounded read for this return.
    pub async fn confirm_returned_account(
        &self,
        target: SessionRef,
        live_revision: u64,
        event_revision: u64,
    ) -> Option<AccountReply<Box<SessionAccountOptions>>> {
        self.read_account_options(target, Some((live_revision, event_revision)))
            .await
    }

    async fn read_account_options(
        &self,
        target: SessionRef,
        returning: Option<(u64, u64)>,
    ) -> Option<AccountReply<Box<SessionAccountOptions>>> {
        let (generation, live_revision, event_revision, cell) = {
            let state = self.lock();
            let attachment = state.attachment.as_ref()?;
            let event_revision = attachment.projection.account_event_revision();
            if returning.is_some_and(|expected| {
                !state.connection.live() || expected != (state.live_revision, event_revision)
            }) || state.focused.as_ref() != Some(&target)
                || attachment.target != target
                || attachment.projection.revoked()
            {
                return None;
            }
            (
                state.generation,
                state.live_revision,
                event_revision,
                attachment.return_options.clone(),
            )
        };
        let read = || async {
            let reply = self
                .account_call::<Box<SessionAccountOptions>>(ClientTool::SessionAccountOptions {
                    target: target.clone(),
                })
                .await;
            if let AccountReply::Answer(options) = &reply {
                let mut state = self.lock();
                if (returning.is_none() || state.connection.live())
                    && state.generation == generation
                    && state.live_revision == live_revision
                    && state.focused.as_ref() == Some(&target)
                    && let Some(a) = state.attachment.as_mut()
                    && a.target == target
                    && std::sync::Arc::ptr_eq(&cell, &a.return_options)
                    && !a.projection.revoked()
                    && a.projection.account_event_revision() == event_revision
                {
                    let projection = &mut a.projection;
                    projection
                        .current_account_profile_id
                        .clone_from(&options.current_profile_id);
                    projection
                        .current_account_label
                        .clone_from(&options.current_label);
                    projection
                        .account_switch_state
                        .clone_from(&options.switch_state);
                    projection.last_account_switch_outcome = None;
                    drop(state);
                    self.notify_change();
                }
            }
            reply
        };
        // Only the automatic return read is shared. Reopening must bypass a cached failure.
        Some(if returning.is_some() {
            cell.get_or_init(read).await.clone()
        } else {
            read().await
        })
    }

    pub async fn account_switch(
        &self,
        id: &str,
        request_id: String,
        target_profile_id: String,
        timing: AccountSwitchTiming,
    ) -> AccountReply<SessionAccountSwitchOutcome> {
        let Some(context) = self.account_context(id) else {
            return AccountReply::Unavailable;
        };
        self.switch_on_attachment(context, request_id, target_profile_id, timing)
            .await
    }

    /// A delayed UI task must never retarget a switch to another endpoint with the same ID.
    pub async fn switch_on_attachment(
        &self,
        context: (u64, SessionRef),
        request_id: String,
        target_profile_id: String,
        timing: AccountSwitchTiming,
    ) -> AccountReply<SessionAccountSwitchOutcome> {
        if self.account_context(&context.1.session_id).as_ref() != Some(&context) {
            return AccountReply::Unavailable;
        }
        let (_, target) = context;
        self.account_call(ClientTool::SessionAccountSwitch {
            target,
            request_id,
            target_profile_id: Some(target_profile_id),
            timing,
        })
        .await
    }
}
