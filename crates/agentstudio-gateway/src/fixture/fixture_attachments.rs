//! Metadata for the in-memory gateway's staged attachments. No uploaded body is displayed.
use super::{FixtureSessionSource, SessionSourceError, Value, json};

impl FixtureSessionSource {
    #[cfg(any(test, feature = "fixture-gateway"))]
    pub(in crate::fixture) fn remember_attachment(
        &self,
        id: &str,
        metadata: Value,
    ) -> Result<(), SessionSourceError> {
        self.driving
            .attachments
            .lock()
            .map_err(|_| SessionSourceError::Unavailable)?
            .insert(id.to_owned(), metadata);
        Ok(())
    }

    pub(super) fn prompt_parts(
        &self,
        prompt: &crate::session::command_requests::PromptRequest,
    ) -> Result<Vec<Value>, SessionSourceError> {
        let stored = self
            .driving
            .attachments
            .lock()
            .map_err(|_| SessionSourceError::Unavailable)?;
        let mut parts =
            vec![json!({"kind":"text","text":prompt.text.as_deref().unwrap_or_default()})];
        for id in &prompt.attachments {
            let mut metadata = stored
                .get(id.as_str())
                .ok_or(SessionSourceError::Denied)?
                .clone();
            if self.client_scenario == crate::fixture::fixture_script::ClientScenario::ExpiredReturn
            {
                metadata
                    .as_object_mut()
                    .ok_or(SessionSourceError::Denied)?
                    .insert("expiresAtMs".into(), json!(0));
            }
            parts.push(metadata);
        }
        Ok(parts)
    }

    pub(super) fn display_prompt(
        &self,
        prompt: &crate::session::command_requests::PromptRequest,
        action: Option<&Value>,
    ) -> Result<String, SessionSourceError> {
        let mut text = display_text(prompt, action);
        for part in self.prompt_parts(prompt)?.into_iter().skip(1) {
            let name = part
                .get("name")
                .and_then(Value::as_str)
                .ok_or(SessionSourceError::Denied)?;
            text.push_str(&format!("\n[file: {name}]"));
        }
        Ok(text)
    }
}

/// R53. Append labels in part order. Neither inline bytes nor viewer source metadata are displayed.
fn display_text(
    prompt: &crate::session::command_requests::PromptRequest,
    action: Option<&Value>,
) -> String {
    let mut text = prompt.text.clone().unwrap_or_default();
    let parts = action
        .and_then(|a| a.get("parts"))
        .and_then(Value::as_array);
    for part in parts.into_iter().flatten() {
        let (label, field) = match part.get("kind").and_then(Value::as_str) {
            Some("skill") => ("skill", "name"),
            Some("fileRef") => ("file", "path"),
            Some("inlineAttachment") => ("attachment", "name"),
            _ => continue,
        };
        let value = part.get(field).and_then(Value::as_str).unwrap_or("unnamed");
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&format!("[{label}:{value}]"));
    }
    text
}
