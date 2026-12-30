//! A choice is an input. A catalog or footer refresh can only read it.

#[derive(Default)]
pub(crate) struct HomeChoice {
    pub(crate) model: Option<HomeModel>,
    pub(crate) effort: Option<String>,
}

pub(crate) struct HomeModel {
    pub(crate) id: String,
    pub(crate) name: String,
}

#[derive(Default)]
pub(crate) struct ModelDraft {
    picked: Option<String>,
}
impl ModelDraft {
    pub(crate) fn has_pick(&self) -> bool {
        self.picked.is_some()
    }

    pub(crate) fn pick(&mut self, model: &str) {
        self.picked = Some(model.to_owned());
    }

    pub(crate) fn display<'a>(
        &'a self,
        reported: Option<&'a str>,
        offered: impl Fn(&str) -> bool,
    ) -> Option<&'a str> {
        self.picked.as_deref().filter(|id| offered(id)).or(reported)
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
