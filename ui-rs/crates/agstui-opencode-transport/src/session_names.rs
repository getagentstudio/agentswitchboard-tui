//! Session names learned by this client, for the lifetime of the window.
use agentstudio_gateway_contract::session_contract::SessionRef;
use agstui_projection::{OlderEdge, ProjectedItem, SanitizedText, SessionProjection};
use std::collections::HashMap;

#[derive(Default)]
pub(crate) struct SessionNames(HashMap<SessionRef, Name>);

#[derive(Default)]
struct Name {
    manual: Option<String>,
    reported: Option<String>,
    first: Option<String>,
    folder: Option<String>,
}

pub(crate) enum NameSource<'a> {
    Manual(&'a str),
    Reported(&'a str),
    Prompt(&'a str),
    Folder(&'a str, &'a str),
}

fn line(text: &str) -> Option<String> {
    let safe = SanitizedText::sanitize(text.lines().find(|line| !line.trim().is_empty())?);
    let line = safe
        .as_str()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (!line.is_empty()).then(|| line.chars().take(240).collect())
}

impl Name {
    fn best(&self) -> Option<&str> {
        self.manual
            .as_deref()
            .or(self.reported.as_deref())
            .or(self.first.as_deref())
            .or(self.folder.as_deref())
    }
}

impl SessionNames {
    pub fn learn(&mut self, target: &SessionRef, source: NameSource<'_>) -> Option<String> {
        let name = self.0.entry(target.clone()).or_default();
        let old = name.best().map(str::to_owned);
        match source {
            NameSource::Manual(title) => name.manual = Some(line(title)?),
            NameSource::Reported(title) => name.reported = Some(line(title)?),
            NameSource::Prompt(text) => {
                if name.first.is_none() {
                    name.first = line(text);
                }
            }
            NameSource::Folder(path, agent) => {
                let folder = std::path::Path::new(path).file_name()?.to_str()?;
                name.folder = Some(format!("{} · {agent}", line(folder)?));
            }
        }
        let current = name.best()?;
        (Some(current) != old.as_deref()).then(|| current.to_owned())
    }

    pub fn has_prompt(&self, target: &SessionRef) -> bool {
        self.0.get(target).is_some_and(|name| name.first.is_some())
    }
    pub fn seen(&self, target: &SessionRef) -> bool {
        self.0.contains_key(target)
    }

    pub fn known(&self, target: &SessionRef) -> Option<&str> {
        self.0.get(target)?.best()
    }
}

pub(crate) fn first_prompt(projection: &SessionProjection) -> Option<&str> {
    // A retained tail alone cannot identify the first prompt.
    if !matches!(projection.older(), OlderEdge::Exhausted)
        || projection.as_of().is_none()
        || projection.needs_fresh_cut()
    {
        return None;
    }
    projection
        .messages()
        .iter()
        .flat_map(|m| &m.items)
        .find_map(|item| match item {
            ProjectedItem::UserMessage { text, .. } => Some(text.text.as_str()),
            _ => None,
        })
}

#[cfg(test)]
#[path = "session_names_test.rs"]
mod tests;

pub(crate) fn display_title(
    row: &agentstudio_gateway_contract::session_list_wire::ListedSession,
) -> String {
    line(&row.title)
        .or_else(|| SanitizedText::short_id(&row.session_id))
        .unwrap_or_else(|| "Session".into())
}
