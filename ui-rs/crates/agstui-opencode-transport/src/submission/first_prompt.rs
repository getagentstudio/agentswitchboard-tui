//! Only a definitive pre-Router refusal permits another first-prompt submission.
use super::{
    DriveEffect, DriveEvent, Response, SwitchboardTransport, ValidatedCommandRequest, refusal,
};
use crate::opencode_transport::Screen;
use agentstudio_gateway_contract::session_command_wire::{
    CommandRefusalCause, SessionCommandArguments, SessionCommandOutcome,
};
use agentstudio_gateway_contract::session_contract::SessionRef;
use std::{sync::Arc, time::Duration};

impl SwitchboardTransport {
    pub(crate) const ADMISSION_DELAYS_MS: [u64; 5] = [150, 300, 500, 750, 1000];
}

impl Screen {
    pub(crate) fn created_start_alias(&self, target: &SessionRef) -> Option<&str> {
        let start = self.selection.attempt.as_ref()?;
        let input = start.setup_echo.as_ref()?;
        let (alias, created) = self.selection.alias.as_ref()?;
        (start.created.as_ref() == Some(target)
            && created == target
            && alias == &input.id
            && self.focused.as_ref() == Some(target)
            && self.pending_focus.is_none()
            && self.connection.live()
            && self.action_block(target).is_none()
            && !self.is_closed(target))
        .then_some(alias.as_str())
    }
}

pub(super) struct FirstPrompt {
    revision: Arc<()>,
    alias: String,
    prompt: SessionCommandArguments,
    text: String,
    delays: std::array::IntoIter<u64, 5>,
}

impl FirstPrompt {
    pub(super) fn capture(screen: &Screen, event: &DriveEvent) -> Option<Self> {
        let DriveEvent::SubmitPrompt {
            target,
            request,
            fallback_composer_text: Some(text),
        } = event
        else {
            return None;
        };
        let start = screen.selection.attempt.as_ref()?;
        let input = start.setup_echo.as_ref()?;
        if start.created.as_ref() != Some(target) {
            return None;
        }
        Some(Self {
            revision: screen.focus_revision.clone(),
            alias: input.id.clone(),
            prompt: request.clone().into_arguments(target.clone()),
            text: text.clone(),
            delays: SwitchboardTransport::ADMISSION_DELAYS_MS.into_iter(),
        })
    }

    fn still_current(&self, screen: &Screen) -> bool {
        let target = &self.prompt.target;
        Arc::ptr_eq(&self.revision, &screen.focus_revision)
            && screen.created_start_alias(target) == Some(self.alias.as_str())
            && !screen
                .selection
                .confirmations
                .get(target)
                .is_some_and(crate::mode_change::Confirmation::blocks)
    }

    pub(super) async fn retry(
        &mut self,
        owner: &SwitchboardTransport,
        outcome: &SessionCommandOutcome,
    ) -> Result<Option<(String, DriveEffect)>, Response> {
        if !matches!(
            outcome,
            SessionCommandOutcome::Refused {
                reason: CommandRefusalCause::NotAdmitted
            }
        ) {
            return Ok(None);
        }
        let Some(delay) = self.delays.next() else {
            return Ok(None);
        };
        let deadline = owner.clock.now().after(Duration::from_millis(delay));
        // Register before checking. A focus loss must wake this wait even when
        // the clock never advances. Unrelated updates cannot extend the deadline.
        loop {
            let changed = owner.admission_changed.notified();
            if !self.still_current(&owner.lock()) {
                return Ok(None);
            }
            tokio::select! {
                biased;
                () = owner.clock.sleep_until(deadline) => break,
                () = changed => {}
            }
        }
        let id = owner.fresh_id()?;
        let mut request = self.prompt.request.clone();
        request.insert("requestId".into(), id.clone().into());
        let request =
            ValidatedCommandRequest::parse(request).map_err(|_| refusal(400, "invalid prompt"))?;
        let target = &self.prompt.target;
        let mut state = owner.lock();
        if !self.still_current(&state)
            || state.core.commands().contains_key(&id)
            || !state
                .core
                .writing_mut()
                .submit(target.clone(), id.clone(), self.text.clone())
        {
            return Ok(None);
        }
        let effect = state
            .core
            .apply(DriveEvent::SubmitPrompt {
                target: target.clone(),
                request,
                fallback_composer_text: Some(self.text.clone()),
            })
            .pop()
            .ok_or_else(|| refusal(409, "command rejected"))?;
        Ok(Some((id, effect)))
    }
}
