pub(crate) use agstui_projection::NameSource;
use agstui_projection::{OlderEdge, ProjectedItem, SanitizedText, SessionProjection};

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
    agstui_projection::title_line(&row.title)
        .or_else(|| SanitizedText::short_id(&row.session_id))
        .unwrap_or_else(|| "Session".into())
}
