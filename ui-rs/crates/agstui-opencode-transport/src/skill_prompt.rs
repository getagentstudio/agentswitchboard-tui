//! An agent command and a skill both travel as text. Only remove the
//! declared mention, never another occurrence of the same words.
use agentstudio_gateway_contract::session_commands_ext_wire::SessionCapabilities;
use serde::Deserialize;
#[derive(Deserialize)]
pub(crate) struct SkillInput {
    id: String,
    mention: Option<Mention>,
}
#[derive(Deserialize)]
struct Mention {
    start: usize,
    end: usize,
    text: String,
}
/// OpenCode measures positions in terminal cells. A unique label remains
/// unambiguous even when wide characters precede it.
fn mention_range(text: &str, mark: &Mention) -> Option<std::ops::Range<usize>> {
    if mark.text.is_empty() || mark.start >= mark.end {
        return None;
    }
    let mut offsets = text.match_indices(&mark.text);
    let first = offsets.next()?.0;
    let start = if offsets.next().is_none() {
        first
    } else {
        if !text.is_ascii() || text.get(mark.start..mark.end) != Some(mark.text.as_str()) {
            return None;
        }
        mark.start
    };
    Some(start..start.checked_add(mark.text.len())?)
}
pub(crate) fn prompt_text(
    text: String,
    command: Option<&str>,
    skills: &[SkillInput],
    caps: Option<&SessionCapabilities>,
) -> Result<String, &'static str> {
    const ONE: &str = "Choose one skill or one command for this prompt.";
    const ABSENT: &str = "This agent no longer offers that. The list is up to date now.";
    let mut body = text;
    let name = match (command, skills) {
        (None, []) => return Ok(body),
        (Some(name), [])
            if caps.is_some_and(|c| {
                c.commands.iter().any(|offered| offered.name == name)
                    || c.skills.iter().any(|offered| offered.name == name)
            }) =>
        {
            name
        }
        (Some(_), []) => return Err(ABSENT),
        (None, [skill]) => {
            let name = &caps
                .and_then(|c| c.skills.iter().find(|s| s.name == skill.id))
                .ok_or(ABSENT)?
                .name;
            if let Some(mark) = &skill.mention {
                body.replace_range(
                    mention_range(&body, mark)
                        .ok_or("This mention isn't clear. Remove it and pick it again.")?,
                    "",
                );
            }
            name.as_str()
        }
        _ => return Err(ONE),
    };
    if name.is_empty() || name.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(ABSENT);
    }
    let rest = body.trim();
    Ok(if rest.is_empty() {
        format!("/{name}")
    } else {
        format!("/{name} {rest}")
    })
}
#[cfg(test)]
#[path = "skill_prompt_test.rs"]
mod tests;

impl crate::SwitchboardTransport {
    pub fn offers_slash(&self, id: &str, name: &str) -> Option<bool> {
        let state = self.lock();
        if !state.selection.slash_complete {
            return None;
        }
        state
            .selection
            .current
            .as_ref()
            .filter(|(target, _)| state.focused.as_ref() == Some(target) && target.session_id == id)
            .map(|(_, caps)| {
                caps.commands.iter().any(|cmd| cmd.name == name)
                    || caps.skills.iter().any(|skill| skill.name == name)
            })
    }
}
