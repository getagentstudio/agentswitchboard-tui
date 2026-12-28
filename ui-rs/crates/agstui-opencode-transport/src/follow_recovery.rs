//! Reconcile the visible chat before resuming its live stream.
use crate::{
    SwitchboardTransport,
    gateway_envelope::ROUTER_UNREACHABLE,
    missed_messages::ShownMessages,
    page_in_flight::PagePurpose,
    page_steps::{PageGoal, PageJob, PageStep},
};
use agentstudio_gateway_contract::{
    session_command_wire::{SessionCommandOutcome as Outcome, SessionCommandStatusArguments},
    session_contract::SessionRef,
};
use agstui_driving_core::{BackendError, CommandLifecycle};

pub(crate) fn router_down(error: &BackendError) -> bool {
    matches!(error,BackendError::Transport{message} if message==ROUTER_UNREACHABLE)
}

impl SwitchboardTransport {
    pub fn router_unreachable(&self) -> bool {
        let screen = self.lock();
        screen.relay_lost.is_none()
            && screen
                .attachment
                .as_ref()
                .is_some_and(|a| a.router_unreachable)
    }

    pub(crate) fn mark_router_down(&self, target: &SessionRef) {
        let state = self.lock();
        let Some(a) = state
            .attachment
            .as_ref()
            .filter(|a| a.target == *target && !a.projection.revoked() && !a.router_unreachable)
        else {
            return;
        };
        let generation = state.generation;
        let should_restart = a.lost_at_ms.is_none();
        drop(state);
        self.note_router_loss(generation);
        if should_restart {
            self.retry_lost(target);
        }
    }

    pub(crate) fn note_router_loss(&self, generation: u64) {
        use agentstudio_gateway_contract::observation_records::{EndReason, SessionObservation};
        let mut state = self.lock();
        if generation != state.generation || state.relay_lost.is_some() {
            return;
        }
        if let Some(a) = state
            .attachment
            .as_mut()
            .filter(|a| !a.projection.revoked())
        {
            a.router_unreachable = true;
            drop(state);
            let _ = self.apply_event(generation, SessionObservation::Ended(EndReason::Lost));
        }
    }

    pub(crate) fn may_follow(&self, generation: u64, target: &SessionRef) -> Option<bool> {
        let state = self.lock();
        let active = state.attachment.as_ref()?;
        (state.relay_lost.is_none()
            && state.generation == generation
            && &active.target == target
            && !state.archived.contains(target)
            && !active.projection.revoked())
        .then_some(active.lost_at_ms.is_some())
    }

    pub(crate) async fn recover_page(
        &self,
        generation: u64,
        target: &SessionRef,
    ) -> Result<(), String> {
        let (shown, previous, step) = {
            let mut state = self.lock();
            if state.generation != generation {
                return Err("session changed".into());
            }
            let a = state
                .attachment
                .as_mut()
                .filter(|a| a.target == *target && !a.projection.revoked())
                .ok_or("detached")?;
            let shown = ShownMessages::of(a);
            let request = a.projection.refresh_newest();
            (
                shown,
                a.projection.as_of().cloned(),
                PageStep::Read(a.send_page(request, PagePurpose::Transcript)),
            )
        };
        PageJob::new(PageGoal::Newest)
            .finish(self, step)
            .await
            .map_err(|_| "page unavailable")?;
        let mut state = self.lock();
        if state.generation != generation {
            return Err("session changed".into());
        }
        let a = state
            .attachment
            .as_mut()
            .filter(|a| {
                a.target == *target && !a.projection.revoked() && a.projection.as_of().is_some()
            })
            .ok_or("no current page")?;
        use agentstudio_gateway_contract::session_read_wire::SessionPosition as Position;
        let same = match (previous.as_ref(), a.projection.as_of()) {
            (
                Some(Position::SavedHistory {
                    history_id: old, ..
                }),
                Some(Position::SavedHistory {
                    history_id: new, ..
                }),
            ) => old == new,
            (
                Some(Position::InMemoryRun {
                    router_run_id: old, ..
                }),
                Some(Position::InMemoryRun {
                    router_run_id: new, ..
                }),
            ) => old == new,
            _ => false,
        };
        if same && !matches!(shown, ShownMessages::ShortOfTail) {
            shown.emit_missed(self, a);
        } else {
            a.forget_first_page();
            a.cursors.clear();
            a.replace_history = true;
        }
        Ok(())
    }

    pub(crate) async fn reconcile_chat(&self, generation: u64, target: SessionRef) {
        let _ = tokio::join!(
            self.sessions(),
            self.refresh_choices(target.clone(), true),
            self.reconcile_commands(generation, &target)
        );
    }

    async fn reconcile_commands(&self, generation: u64, target: &SessionRef) {
        if self.may_follow(generation, target) != Some(false) {
            return;
        }
        // R42. A lost answer can mean that the Router already saved the prompt.
        let unknown: Vec<_> = self
            .lock()
            .core
            .commands()
            .values()
            .filter(|c| {
                c.target == *target
                    && matches!(
                        c.lifecycle,
                        CommandLifecycle::UncertainTransport { .. }
                            | CommandLifecycle::Wire(
                                Outcome::Unknown { .. }
                                    | Outcome::Unreachable
                                    | Outcome::CannotTellYet
                                    | Outcome::Waiting
                                    | Outcome::InFlight
                            )
                    )
            })
            .map(|c| c.command_id.clone())
            .collect();
        for command_id in unknown {
            if self.may_follow(generation, target) != Some(false) {
                break;
            }
            let original = command_id.clone();
            self.check_status(SessionCommandStatusArguments {
                target: target.clone(),
                command_id,
            })
            .await;
            self.update_screen(|state| {
                if let Some(command) = state.core.commands().get(&original)
                    && command.target == *target
                    && command.kind == agstui_driving_core::CommandKind::Prompt
                    && matches!(
                        command.lifecycle,
                        CommandLifecycle::Wire(
                            Outcome::NotAdmitted | Outcome::Cancelled | Outcome::Refused { .. }
                        )
                    )
                    && let Some(text) = command.returned_text.clone()
                {
                    state.undelivered.push_back((target.clone(), text));
                }
            });
        }
    }
    /// Consume the already published replacement through the store's ordinary page request.
    pub fn take_history_replacement(&self, id: &str) -> bool {
        let mut state = self.lock();
        let Some(a) = state.attachment.as_mut().filter(|a| {
            a.target.session_id == id && a.lost_at_ms.is_none() && !a.projection.revoked()
        }) else {
            return false;
        };
        if !std::mem::take(&mut a.replace_history) {
            return false;
        }
        a.jump_published = true;
        true
    }

    pub fn take_undelivered(&self, id: &str) -> Option<String> {
        let mut state = self.lock();
        let target = state
            .focused
            .as_ref()
            .filter(|t| t.session_id == id && !state.archived.contains(*t))?;
        if state
            .attachment
            .as_ref()
            .is_none_or(|a| a.projection.revoked() || a.target != *target)
        {
            return None;
        }
        let position = state.undelivered.iter().position(|(t, _)| t == target)?;
        state.undelivered.remove(position).map(|(_, text)| text)
    }
}
