//! The effort the user chose for the focused composer's next settings request.
use agentstudio_gateway_contract::session_commands_ext_wire::SessionCapabilities;

#[derive(Default)]
pub(crate) struct EffortDraft {
    picked: Option<String>,
}

impl EffortDraft {
    pub(crate) fn has_pick(&self) -> bool {
        self.picked.is_some()
    }

    pub(crate) fn pick(&mut self, effort: &str) {
        self.picked = Some(effort.to_owned());
    }

    pub(crate) fn display(&self, offered: &[String], reported: Option<&str>) -> Option<String> {
        let available = |value: &&str| offered.iter().any(|v| v == *value);
        self.picked
            .as_deref()
            .filter(available)
            .or_else(|| reported.filter(available))
            .filter(|value| *value != "default")
            .map(str::to_owned)
    }

    pub(crate) fn take_change(
        &mut self,
        caps: &SessionCapabilities,
        request: &adapter_api::generated::ModelRef,
    ) -> Option<String> {
        let picked = self.picked.as_ref()?;
        let variant = (picked != "default").then_some(picked);
        let offered = caps
            .models
            .iter()
            .any(|model| model.id == request.id && model.efforts.contains(picked))
            || (caps.current.model.as_deref() == Some(request.id.as_str())
                && crate::client_selection::reported_model_offered_efforts(&caps.models)
                    .contains(picked));
        if variant != request.variant.as_ref() || !offered {
            return None;
        }
        self.picked
            .take()
            .filter(|value| caps.current.effort.as_ref() != Some(value))
    }
}

#[cfg(test)]
#[path = "effort_draft_test.rs"]
mod tests;
