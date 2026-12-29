//! One publication point for the settings reply and every capabilities read.
use crate::{
    SwitchboardTransport,
    client_catalog::READ_FAILED,
    client_selection::{CatalogNotice, program, selection},
    opencode_transport::Screen,
};
use agentstudio_gateway_contract::{
    session_commands_ext_wire::{SessionCapabilities, client},
    session_contract::SessionRef,
};
use agstui_driving_core::{METADATA_CALL_BUDGET, run_with_budget};
use agstui_projection::{MessageIdentity, router_reason_words as words};
use serde_json::json;
use std::sync::Arc;

impl SwitchboardTransport {
    pub(crate) async fn refresh_choices(&self, target: SessionRef, notify: bool) {
        let gate = self.lock().selection.choices_read.clone();
        self.read_choices(target, notify, gate).await;
    }
    pub(crate) async fn return_choices(&self, target: SessionRef, revision: Arc<()>) {
        let mut pause = 1;
        let mut gate = self.lock().selection.choices_read.clone();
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
            let Some(next) = self.try_choices(target.clone(), true, gate, true).await else {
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
        let _ = self.try_choices(target, notify, gate, false).await;
    }
    async fn try_choices(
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
        if !Arc::ptr_eq(&gate, &self.lock().selection.choices_read) {
            return None;
        }
        let label = self.session_mac(&target);
        let arguments = SessionCapabilitiesArguments {
            target: target.clone(),
        };
        let reply = run_with_budget(
            self.clock.as_ref(),
            METADATA_CALL_BUDGET,
            self.backend.session_capabilities(arguments),
        )
        .await;

        let mut screen = self.lock();
        if !Arc::ptr_eq(&gate, &screen.selection.choices_read)
            || screen.focused.as_ref() != Some(&target)
        {
            return None;
        }
        screen.selection.choices_read = Default::default();
        screen.selection.slash_complete = false;
        if !matches!(&reply, Ok(Ok(_)))
            && let Some(pending) = screen.selection.confirmations.get_mut(&target)
        {
            pending.failed_mode_read(self, &target);
        }
        if !returning
            && let Err(error) = &reply
            && let Some(cause) = crate::follow_recovery::loss_cause(error)
        {
            drop(screen);
            self.restart_after_loss(&target, cause);
            return None;
        }
        let codex = !screen.connection.relay_closed() && screen.selection.reachable_codex(&target);
        let capabilities = match reply {
            Ok(Ok(capabilities)) => capabilities,
            other => {
                let retry = other.is_err()
                    || matches!(&other,Ok(Err(reason)) if !matches!(reason.as_str(),"olderGateway"|"olderRouter"|"refused"));
                let message = match other {
                    Ok(Err(reason)) if reason == "olderGateway" => {
                        CatalogNotice::OlderRouter(words::RESTART_GATEWAY.into())
                    }
                    Ok(Err(reason)) if reason == "olderRouter" => {
                        CatalogNotice::OlderRouter(words::older(&label))
                    }
                    Ok(Err(reason))
                        if codex
                            && screen.selection.current.as_ref().is_none_or(|(_, caps)| {
                                crate::client_selection::codex_disconnected(caps)
                            })
                            && reason == "refused" =>
                    {
                        screen.selection.current = None;
                        CatalogNotice::CodexDisconnected
                    }
                    Ok(Err(reason)) if reason == "refused" => {
                        CatalogNotice::ChoicesUnavailable(words::CHOICES_REFUSED.into())
                    }
                    _ => CatalogNotice::ChoicesUnavailable(READ_FAILED.to_owned()),
                };
                screen.selection.catalog_notice = Some(message);
                if screen.selection.send_block(&target).is_some() {
                    self.attached.send_replace(None);
                }
                // A failed read publishes no new choices. Keep the current lists.
                return retry.then(|| screen.selection.choices_read.clone());
            }
        };
        screen.selection.catalog_notice = if !screen.connection.relay_closed()
            && screen.selection.listed_codex(&target)
            && crate::client_selection::codex_disconnected(&capabilities)
        {
            self.attached.send_replace(None);
            Some(CatalogNotice::CodexDisconnected)
        } else if capabilities.models.is_empty() && capabilities.modes.is_empty() {
            Some(CatalogNotice::ChoicesUnavailable(words::action(
                client::ActionReason::NoCatalogue,
                program(capabilities.agent_program).1,
            )))
        } else {
            None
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
                .get(&target)
                .is_some_and(|pending| pending.readable() || !pending.blocks());
        if confirmed {
            if named {
                screen.selection.confirmations.remove(&target);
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
            && screen.selection.confirmations.contains_key(&target)
            && screen
                .selection
                .current
                .as_ref()
                .is_some_and(|(t, _)| t == &target)
        {
            // An older read must not move the editor underneath a waiting submit.
            return None;
        }
        let changed = self.install_choices(&mut screen, &target, *capabilities, false) || confirmed;
        drop(screen);
        if notify || changed {
            self.invalidate_lists();
        }
        if changed {
            self.notify_change();
        }
        None
    }

    pub(crate) fn install_choices(
        &self,
        screen: &mut Screen,
        target: &SessionRef,
        capabilities: SessionCapabilities,
        local_change: bool,
    ) -> bool {
        let previous = screen
            .selection
            .current
            .as_ref()
            .filter(|(session, _)| session == target)
            .map(|(_, caps)| caps);
        let changed = previous != Some(&capabilities);
        let mode = capabilities
            .current
            .mode
            .as_ref()
            .and_then(|id| capabilities.modes.iter().find(|m| m.id == *id));
        let model = capabilities
            .current
            .model
            .as_ref()
            .and_then(|id| capabilities.models.iter().find(|m| m.id == *id));
        let awaiting_model = !local_change
            && screen.selection.stale_choices.as_ref() == Some(target)
            && screen.selection.last_known.contains_key(target)
            && matches!(
                capabilities.current.model.as_deref(),
                None | Some("" | "default")
            );
        if awaiting_model {
            // The reconnect snapshot has modes, but no model report yet. Keep the display only.
            screen.selection.stale_choices = Some(target.clone());
        } else if let Some(model) = model.filter(|m| m.id != "default") {
            let reported = mode.map_or_else(
                || model.name.clone(),
                |m| format!("{} · {}", m.name, model.name),
            );
            let label =
                agstui_projection::SanitizedText::sanitize(&format!("Last known · {reported}"));
            screen
                .selection
                .last_known
                .insert(target.clone(), label.as_str().to_owned());
            screen.selection.stale_choices = None;
        } else if capabilities.models.is_empty() && capabilities.modes.is_empty() {
            screen.selection.stale_choices = Some(target.clone());
        } else {
            screen.selection.stale_choices = None;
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
        changed
    }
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
