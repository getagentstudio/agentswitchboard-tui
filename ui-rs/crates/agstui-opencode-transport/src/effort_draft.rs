//! The effort the user chose for the focused composer's next settings request.
use agentstudio_gateway_contract::session_commands_ext_wire::SessionCapabilities;

#[derive(Default)]
pub(crate) struct EffortDraft {
    shown: Option<ShownEffort>,
    picked: Option<String>,
}

struct ShownEffort {
    model: String,
    agent: String,
    reported: Option<String>,
    variant: Option<String>,
    offered: Vec<String>,
}

impl EffortDraft {
    pub(crate) fn invalidate_display(&mut self) {
        self.shown = None;
    }

    pub(crate) fn observe(
        &mut self,
        model: &str,
        agent: &str,
        offered: &[String],
        reported: Option<&str>,
        variant: Option<&str>,
    ) -> Option<String> {
        // OpenCode can change the variant as a side effect of changing any
        // of these inputs. Only a variant change in the same list is a pick.
        let variant_changed = self.shown.as_ref().is_some_and(|last| {
            last.model == model
                && last.agent == agent
                && last.offered == offered
                && last.reported.as_deref() == reported
                && last.variant.as_deref() != variant
        });
        let available = |value: &str| offered.iter().any(|v| v == value);
        let choice = variant.unwrap_or("default");
        if variant_changed && available(choice) {
            self.picked = Some(choice.to_owned());
        }
        self.picked.take_if(|p| !available(p));
        let display = self
            .picked
            .as_deref()
            .or(reported)
            .filter(|v| *v != "default" && available(v))
            .map(str::to_owned);
        // Store the corrected display before set_variant synchronously notifies again.
        self.shown = Some(ShownEffort {
            model: model.into(),
            agent: agent.into(),
            reported: reported.map(str::to_owned),
            variant: display.clone(),
            offered: offered.to_vec(),
        });
        display
    }

    pub(crate) fn take_change(
        &mut self,
        caps: &SessionCapabilities,
        request: &adapter_api::generated::ModelRef,
    ) -> Option<String> {
        // An unchanged submit may not trigger another notification before
        // the next pick. Consume intent, keeping the display as a baseline.
        let picked = self.picked.take()?;
        let shown = self.shown.as_ref()?;
        (shown.model == request.id
            && shown.variant == request.variant
            && caps.current.effort.as_ref() != Some(&picked)
            && caps
                .models
                .iter()
                .any(|m| m.id == request.id && m.efforts.contains(&picked)))
        .then_some(picked)
    }
}

#[cfg(test)]
#[path = "effort_draft_test.rs"]
mod tests;
