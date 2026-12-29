use crate::{PluginHandle, SwitchboardPluginState};
use opencode_plugin_abi::Read;

pub(crate) struct PromptReason {
    session: Option<String>,
    text: String,
    message: String,
}
impl PluginHandle {
    /// The native shell scopes its binding to the window's event loop.
    pub fn for_window() -> Option<Self> {
        crate::plugin_binding::bound().ok()
    }
}
impl SwitchboardPluginState {
    pub fn explain_prompt(&self, session: Option<String>, text: &str, message: &str) {
        if text.is_empty() {
            return;
        }
        self.interaction().refusal = Some(PromptReason {
            session,
            text: text.replace("\r\n", "\n"),
            message: message.to_owned(),
        });
        self.refresh();
    }
    pub fn clear_prompt_reason(&self) {
        if self.interaction().refusal.take().is_some() {
            self.refresh();
        }
    }
    pub(crate) fn prompt_reason(&self, read: &dyn Read, session: Option<&str>) -> Option<String> {
        let text = read.composer()?.text.replace("\r\n", "\n");
        let message = self
            .interaction()
            .refusal
            .as_ref()
            .filter(|r| r.session.as_deref() == session && r.text == text)?
            .message
            .clone();
        Some(message)
    }
}
