//! One publication point for the settings reply and every capabilities read.
use crate::{
    SwitchboardTransport,
    client_selection::{FallbackRequest, program, selection},
    opencode_transport::Screen,
};
use agentstudio_gateway_contract::{
    session_commands_ext_wire::{SessionCapabilities, client},
    session_contract::SessionRef,
};
use agstui_driving_core::session_choices::{
    ChoicesFacts, ChoicesFailureKind as Failure, SessionChoicesEffect as Effect,
    SessionChoicesEvent as Event, SessionChoicesState as State,
};
use agstui_driving_core::{METADATA_CALL_BUDGET, run_with_budget};
use agstui_projection::MessageIdentity;

use serde_json::json;
use std::sync::Arc;

impl SwitchboardTransport {
    pub(crate) async fn refresh_choices(&self, target: SessionRef, notify: bool) {
        let gate = self.lock().selection.choices_read.clone();
        self.read_choices(target, notify, gate).await;
    }
    pub(crate) async fn return_choices(&self, target: SessionRef, revision: Arc<()>) {
        let gate = self.lock().selection.choices_read.clone();
        self.retry_choices(target, revision, gate, true).await;
    }
    async fn retry_choices(
        &self,
        target: SessionRef,
        revision: Arc<()>,
        mut gate: Arc<tokio::sync::Mutex<()>>,
        returning: bool,
    ) {
        let mut pause = if returning { 1 } else { 2 };
        loop {
            {
                let state = self.lock();
                if !state.connection.live()
                    || !Arc::ptr_eq(&revision, &state.focus_revision)
                    || state.focused.as_ref() != Some(&target)
                    || state.is_archived(&target)
                    || state.is_closed(&target)
                {
                    return;
                }
            }
            let Some(next) = self
                .try_choices(target.clone(), true, gate, returning)
                .await
            else {
                return;
            };
            gate = next;
            self.clock
                .sleep_until(
                    self.clock
                        .now()
                        .after(std::time::Duration::from_secs(pause)),
                )
                .await;
            pause = (pause * 2).min(30);
        }
    }
    pub(crate) async fn read_choices(
        &self,
        target: SessionRef,
        notify: bool,
        gate: Arc<tokio::sync::Mutex<()>>,
    ) {
        let Some(next) = self.try_choices(target.clone(), notify, gate, false).await else {
            return;
        };
        // The machine requests retries for initial failures and stale catalogs.
        // A newer read or settings write retires this generation.
        let mut screen = self.lock();
        if !Arc::ptr_eq(&next, &screen.selection.choices_read) {
            return;
        }
        if let Some(retry) = screen.selection.choices_retry.take() {
            retry.abort();
        }
        self.schedule_choices_retry(&mut screen, target, next);
    }

    pub(crate) fn schedule_choices_retry(
        &self,
        screen: &mut Screen,
        target: SessionRef,
        next: Arc<tokio::sync::Mutex<()>>,
    ) {
        let revision = screen.focus_revision.clone();
        let owner = self.clone();
        let delay = self
            .clock
            .sleep_until(self.clock.now().after(std::time::Duration::from_secs(1)));
        screen.selection.choices_retry = Some(tokio::spawn(async move {
            delay.await;
            owner.retry_choices(target, revision, next, false).await;
        }));
    }
    pub(crate) async fn try_choices(
        &self,
        target: SessionRef,
        notify: bool,
        gate: Arc<tokio::sync::Mutex<()>>,
        returning: bool,
    ) -> Option<Arc<tokio::sync::Mutex<()>>> {
        use agentstudio_gateway_contract::session_commands_ext_wire::SessionCapabilitiesArguments;
        // All callers sharing this gate join one read. A settings reply
        // or a focus change retires an older read before it can publish.
        let _reader = gate.lock().await;
        {
            let mut screen = self.lock();
            if !Arc::ptr_eq(&gate, &screen.selection.choices_read)
                || screen.focused.as_ref() != Some(&target)
            {
                return None;
            }
            let start = if returning {
                Event::Reconnected
            } else {
                Event::ReadStarted
            };
            if !screen
                .selection
                .choices
                .apply(start)
                .contains(&Effect::FetchCapabilities)
            {
                return None;
            }
        }
        let arguments = SessionCapabilitiesArguments {
            target: target.clone(),
        };
        let reply = run_with_budget(
            self.clock.as_ref(),
            METADATA_CALL_BUDGET,
            self.backend.session_capabilities(arguments),
        )
        .await;

        let mut fallback = None;
        let retry = self.finish_choices(&target, &gate, reply, notify, returning, &mut fallback);
        if let Some(request) = fallback {
            self.fetch_fallback(&target, request).await;
        }
        retry
    }

    async fn fetch_fallback(&self, target: &SessionRef, request: FallbackRequest) {
        use agentstudio_gateway_contract::session_commands_ext_wire::ClientTool;
        let call = ClientTool::SessionStartOptions {
            endpoint: target.endpoint.clone(),
            workspace_id: request.workspace,
        };
        let Ok(options) = self
            .router_tool::<client::StartOptions>(call, &self.session_mac(target))
            .await
        else {
            return;
        };
        let mut screen = self.lock();
        if !Arc::ptr_eq(&request.generation, &screen.selection.choices_read)
            || screen.focused.as_ref() != Some(target)
            || screen.selection.choices.state() != State::NotLoadedFallback
            || screen
                .selection
                .last
                .as_ref()
                .is_none_or(|row| row.machine_id != request.machine)
        {
            return;
        }
        screen
            .selection
            .remember_options(&request.machine, &options);
        let Some(catalog) = screen
            .selection
            .fallback_catalog(&request.machine, request.program)
            .cloned()
        else {
            return;
        };
        if !screen
            .selection
            .choices
            .apply(Event::FallbackCatalogArrived)
            .contains(&Effect::PublishFallback)
        {
            return;
        }
        let Some((_, caps)) = screen
            .selection
            .current
            .as_mut()
            .filter(|(t, c)| t == target && c.agent_program == request.program)
        else {
            return;
        };
        catalog.install(caps);
        screen.refresh_metadata = Some(target.clone());
        drop(screen);
        self.invalidate_lists();
        self.notify_change();
    }

    fn finish_choices(
        &self,
        target: &SessionRef,
        gate: &Arc<tokio::sync::Mutex<()>>,
        reply: Result<agstui_driving_core::CapabilitiesResult, agstui_driving_core::BackendError>,
        notify: bool,
        returning: bool,
        fallback: &mut Option<FallbackRequest>,
    ) -> Option<Arc<tokio::sync::Mutex<()>>> {
        let mut screen = self.lock();
        if !Arc::ptr_eq(gate, &screen.selection.choices_read)
            || screen.focused.as_ref() != Some(target)
        {
            return None;
        }
        screen.selection.choices_read = Default::default();
        screen.selection.slash_complete = false;
        if !matches!(&reply, Ok(Ok(_)))
            && let Some(pending) = screen.selection.confirmations.get_mut(target)
        {
            pending.failed_mode_read(self, target);
        }
        if !returning
            && let Err(error) = &reply
            && let Some(cause) = crate::follow_recovery::loss_cause(error)
        {
            drop(screen);
            self.restart_after_loss(target, cause);
            return None;
        }
        let codex = !screen.connection.relay_closed() && screen.selection.reachable_codex(target);
        let capabilities = match reply {
            Ok(Ok(capabilities)) => capabilities,
            other => {
                let failure = match other {
                    Ok(Err(reason)) if reason == "olderGateway" => Failure::OlderGateway,
                    Ok(Err(reason)) if reason == "olderRouter" => Failure::OlderRouter,
                    Ok(Err(reason))
                        if reason == "refused"
                            && codex
                            && screen.selection.current.as_ref().is_none_or(|(_, caps)| {
                                crate::client_selection::codex_disconnected(caps)
                            }) =>
                    {
                        screen.selection.current = None;
                        Failure::CodexDisconnected
                    }
                    // The first accepted prompt retires the start attempt before
                    // its scheduled read. Only this focus keeps the retry budget.
                    Ok(Err(reason))
                        if reason == "refused"
                            && screen.selection.current.is_none()
                            && (matches!(
                                screen.selection.choices.state(),
                                State::AdmissionPending(_)
                            ) || screen
                                .selection
                                .attempt
                                .as_ref()
                                .and_then(|a| a.created.as_ref())
                                == Some(target)) =>
                    {
                        Failure::AdmissionPending
                    }
                    Ok(Err(reason)) if reason == "refused" => Failure::Refused,
                    _ => Failure::TransportFailed,
                };
                let effects = screen.selection.choices.apply(Event::ReadFailed(failure));
                let retry = effects.contains(&Effect::ScheduleRetry);
                if screen.selection.send_block(target).is_some() {
                    self.attached.send_replace(None);
                }
                let next = retry.then(|| screen.selection.choices_read.clone());
                drop(screen);
                self.admission_changed.notify_waiters();
                if effects.contains(&Effect::PublishStale) {
                    self.invalidate_lists();
                    self.notify_change();
                }
                return next;
            }
        };
        let named = capabilities.current.mode.as_ref().is_some_and(|id| {
            id == "auto"
                || capabilities
                    .modes
                    .iter()
                    .any(|m| m.id == *id && !m.name.is_empty())
        });
        let confirmed = screen.connection.live()
            && screen
                .selection
                .confirmations
                .get(target)
                .is_some_and(|pending| pending.readable() || !pending.blocks());
        if confirmed {
            if named {
                screen.selection.confirmations.remove(target);
            } else {
                screen.selection.confirmations.insert(
                    target.clone(),
                    crate::mode_change::Confirmation::Unknown(
                        "The agent doesn't name its mode. Press Enter to send, or choose a mode.",
                    ),
                );
            }
            screen.selection.model = Default::default();
            screen.selection.effort = Default::default();
        }
        if !confirmed
            && screen.selection.confirmations.contains_key(target)
            && screen
                .selection
                .current
                .as_ref()
                .is_some_and(|(t, _)| t == target)
        {
            // An older read must not move the editor underneath a waiting submit.
            return None;
        }
        let (changed, effects) = self.install_choices(&mut screen, target, *capabilities, false);
        let changed = changed || confirmed;
        let retry = effects
            .contains(&Effect::ScheduleRetry)
            .then(|| screen.selection.choices_read.clone());
        if effects.contains(&Effect::FetchEndpointFallback)
            && let Some(row) = screen.selection.last.as_ref().filter(|row| {
                row.session_id == target.session_id
                    && row.endpoint.as_ref() == Some(&target.endpoint)
            })
            && let Some(workspace) = row.workspace_id.clone()
            && let Some((_, caps)) = &screen.selection.current
        {
            *fallback = Some(FallbackRequest {
                machine: row.machine_id.clone(),
                workspace,
                program: caps.agent_program,
                generation: screen.selection.choices_read.clone(),
            });
        }
        drop(screen);
        if notify || changed {
            self.invalidate_lists();
        }
        if changed {
            self.notify_change();
        }
        retry
    }

    pub(crate) fn install_choices(
        &self,
        screen: &mut Screen,
        target: &SessionRef,
        mut capabilities: SessionCapabilities,
        local_change: bool,
    ) -> (bool, Vec<Effect>) {
        let prior_state = screen.selection.choices.state();
        let awaiting_model = !local_change
            && (screen.selection.stale_report()
                || capabilities.state == client::AgentLoadState::NotLoaded)
            && screen.selection.last_known.contains_key(target)
            && matches!(
                capabilities.current.model.as_deref(),
                None | Some("" | "default")
            );
        let effects = if local_change {
            vec![]
        } else {
            let effects = apply_report(
                &mut screen.selection,
                target,
                &mut capabilities,
                screen.connection.relay_closed(),
            );
            if screen.selection.send_block(target).is_some() {
                self.attached.send_replace(None);
            }
            effects
        };
        let previous = screen
            .selection
            .current
            .as_ref()
            .filter(|(session, _)| session == target)
            .map(|(_, caps)| caps);
        let changed =
            previous != Some(&capabilities) || prior_state != screen.selection.choices.state();
        let mode = capabilities
            .current
            .mode
            .as_ref()
            .and_then(|id| capabilities.modes.iter().find(|m| m.id == *id));
        let model = capabilities
            .current
            .model
            .as_deref()
            .filter(|id| !id.is_empty() && *id != "default");
        // An empty refresh retains the earlier label, even if it echoes a bare model ID.
        if !awaiting_model
            && !effects.contains(&Effect::PublishStale)
            && let Some(id) = model
        {
            let name = capabilities
                .models
                .iter()
                .find(|m| m.id == id)
                .map_or(id, |model| model.name.as_str());
            let reported = mode.map_or_else(|| name.to_owned(), |m| format!("{} · {name}", m.name));
            let label =
                agstui_projection::SanitizedText::sanitize(&format!("Last known · {reported}"));
            screen
                .selection
                .last_known
                .insert(target.clone(), label.as_str().to_owned());
        } else if local_change || (!awaiting_model && !screen.selection.stale_report()) {
            screen.selection.last_known.remove(target);
        }
        let (changed_mode, changed_model) = previous.map_or((false, false), |prior| {
            selection_changes(prior, &capabilities, local_change)
        });
        if changed {
            screen.refresh_metadata = Some(target.clone());
        }
        if let Some(folder) = capabilities.working_directory.as_deref() {
            self.learn_name(
                screen,
                target,
                crate::session_names::NameSource::Folder(
                    folder,
                    program(capabilities.agent_program).1,
                ),
            );
        }
        screen.selection.folder = capabilities.working_directory.clone();
        if let Some(a) = screen.attachment.as_mut().filter(|a| &a.target == target) {
            a.labels.agent = program(capabilities.agent_program).1;
            if !awaiting_model
                && let Some(turn) = a.projection.running_turn_id()
                && a.labels.correct(turn, &capabilities)
            {
                for message in a.projection.messages().iter().filter(|m| {
                    m.turn_id.as_deref() == Some(turn)
                        && matches!(m.identity, MessageIdentity::AssistantGroup { .. })
                }) {
                    self.correct_step(
                        &target.session_id,
                        message,
                        &a.labels,
                        a.started_live_messages.contains(&message.stable_id),
                        a.opened_at_ms,
                    );
                }
            }
        }
        let (agent, model) = selection(&capabilities);
        screen.selection.slash_complete =
            matches!(capabilities.state, client::AgentLoadState::Loaded);
        screen.selection.current = Some((target.clone(), capabilities));
        if changed_mode {
            self.emit(
                "session.agent.selected",
                json!({"sessionID":target.session_id,"agent":agent}),
            );
        }
        if changed_model {
            self.emit(
                "session.model.selected",
                json!({"sessionID":target.session_id,"model":model}),
            );
        }
        (changed, effects)
    }
}

fn apply_report(
    selection: &mut crate::client_selection::ClientSelection,
    target: &SessionRef,
    caps: &mut SessionCapabilities,
    relay_closed: bool,
) -> Vec<Effect> {
    use client::{ActionAvailability, ActionReason, AgentLoadState};
    if selection.choices.state() == State::Idle {
        selection.choices.apply(Event::ReadStarted);
    }
    let machine = selection
        .last
        .as_ref()
        .filter(|row| {
            row.session_id == target.session_id && row.endpoint.as_ref() == Some(&target.endpoint)
        })
        .map(|row| row.machine_id.clone());
    let cached = machine
        .as_deref()
        .and_then(|id| selection.fallback_catalog(id, caps.agent_program));
    let facts = ChoicesFacts {
        loaded: caps.state == AgentLoadState::Loaded,
        has_choices: !caps.models.is_empty() || !caps.modes.is_empty(),
        can_change_settings: matches!(
            caps.can.change_settings,
            ActionAvailability::Yes(_) | ActionAvailability::No(ActionReason::NotLoaded)
        ),
        codex_disconnected: !relay_closed
            && selection.listed_codex(target)
            && crate::client_selection::codex_disconnected(caps),
        has_fallback_catalog: cached.is_some(),
    };
    let effects = selection.choices.apply(Event::ReplyReceived(facts));
    if !facts.loaded && effects.contains(&Effect::PublishAuthoritative) {
        crate::client_selection::ChoiceCatalog::ensure_default(caps);
    }
    if effects.contains(&Effect::PublishAuthoritative)
        && facts.loaded
        && let Some(machine) = machine
    {
        selection.remember_catalog(&machine, caps.agent_program, &caps.modes, &caps.models);
    } else if effects.contains(&Effect::PublishFallback)
        && let Some(catalog) = machine
            .as_deref()
            .and_then(|id| selection.fallback_catalog(id, caps.agent_program))
    {
        catalog.clone().install(caps);
    }
    effects
}

impl SwitchboardTransport {
    /// Update the live editor without appending a selection event to the transcript.
    pub fn take_reported_info(&self, id: &str) -> Option<adapter_api::generated::SessionInfo> {
        let mut screen = self.lock();
        let pending = screen.refresh_metadata.as_ref()?;
        if pending.session_id != id || screen.focused.as_ref() != Some(pending) {
            return None;
        }
        let row = screen.focused_row(id)?;
        let info = serde_json::from_value(screen.listed_info(row)).ok()?;
        screen.refresh_metadata = None;
        Some(info)
    }
}

fn selection_changes(
    old: &SessionCapabilities,
    new: &SessionCapabilities,
    local: bool,
) -> (bool, bool) {
    if old.agent_program != new.agent_program
        || (!local
            && (!matches!(old.state, client::AgentLoadState::Loaded)
                || !matches!(new.state, client::AgentLoadState::Loaded)))
    {
        return (false, false);
    }
    let named_mode = |c: &SessionCapabilities| {
        c.current.mode.as_ref().is_some_and(|id| {
            (id == "auto" && (local || !c.modes.is_empty()))
                || c.modes.iter().any(|m| m.id == *id && !m.name.is_empty())
        })
    };
    let named_model = |c: &SessionCapabilities| {
        c.current.model.as_ref().is_some_and(|id| {
            id != "default" && c.models.iter().any(|m| m.id == *id && !m.name.is_empty())
        })
    };
    let modes =
        old.current.mode != new.current.mode && named_mode(new) && (local || named_mode(old));
    let model = old.current.model != new.current.model;
    let effort = old.current.effort != new.current.effort
        && (local || old.current.effort.is_some() && new.current.effort.is_some());
    let models = (model || effort) && (local || named_model(old) && named_model(new));
    (modes, models)
}

#[cfg(test)]
#[path = "capability_refresh_test.rs"]
mod tests;
