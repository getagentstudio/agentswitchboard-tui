//! Only a local model change in a stable mode is a picker action.
//! OpenCode also changes the displayed model when it changes agents.
#[derive(Default)]
pub(crate) struct ModelDraft {
    shown: Option<(String, String)>,
    picked: Option<String>,
}
impl ModelDraft {
    pub fn observe(&mut self, agent: &str, model: &str, reported: Option<&str>) -> String {
        if self
            .shown
            .as_ref()
            .is_some_and(|(mode, last)| mode == agent && last != model)
        {
            if Some(model) == reported {
                self.picked = None;
            } else {
                self.picked = Some(model.to_owned());
            }
        }
        let display = self.picked.as_deref().or(reported).unwrap_or(model);
        // A requested display can be absent from the local catalog until its next sync.
        self.shown = Some((agent.into(), model.into()));
        display.into()
    }

    pub fn take_change(&mut self, requested: &str, current: Option<&str>) -> Option<String> {
        self.picked
            .take_if(|pick| pick == requested)
            .filter(|pick| pick != "default" && Some(pick.as_str()) != current)
    }
}

#[cfg(test)]
#[path = "model_draft_test.rs"]
mod tests;
