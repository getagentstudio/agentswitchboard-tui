use crate::{PluginHandle, SwitchboardPluginState, dialog_layout::Grid};
use opencode_plugin_abi::{Node, Read, Span};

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
    pub(crate) fn prompt_reason(
        &self,
        read: &dyn Read,
        session: Option<&str>,
        width: u16,
    ) -> Option<Node> {
        let text = read.composer()?.text.replace("\r\n", "\n");
        let message = self
            .interaction()
            .refusal
            .as_ref()
            .filter(|r| r.session.as_deref() == session && r.text == text)?
            .message
            .clone();
        let cols = read.info().size.0;
        let grid = Grid {
            width: usize::from(
                if width == 0 { cols } else { width.min(cols) }
                    .saturating_sub(6)
                    .max(1),
            ),
            rows: 0,
            read,
        };
        Some(Node::column(
            grid.wrap(&message)
                .into_iter()
                .map(|line| Node::text([Span::new(line).bold()]))
                .collect(),
        ))
    }
}
