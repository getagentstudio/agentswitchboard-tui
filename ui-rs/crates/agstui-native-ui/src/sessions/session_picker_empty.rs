use super::{List, Picker, Tui, truncate_width};
use agstui_projection::router_reason_words::LOGIN_REQUIRED;
use opentui::prelude::*;

impl Picker {
    pub(super) fn paint_empty(&self, ui: &Tui, sessions: &List, width: usize) {
        let theme = ui.page();
        let line = |message: &str, color| {
            let handle = self.handle.clone();
            self.body.add(
                &Text::new(&ui.app, truncate_width(message, width))
                    .height(1)
                    .fg(color)
                    .on_mouse(move |_, event| {
                        if event.kind == MouseEventKind::Up(MouseButton::Left) {
                            handle.retry_sessions();
                        }
                    }),
            );
        };
        let message = match sessions {
            List::Error { message, .. } if message == LOGIN_REQUIRED => {
                if width >= LOGIN_REQUIRED.len() {
                    line(LOGIN_REQUIRED, theme.text.base);
                    "Waiting for sign-in… · Press r to retry"
                } else {
                    line("You are signed out on this Mac.", theme.text.base);
                    line("Run: codex-router central login", theme.text.base);
                    "Waiting for sign-in… · r retry"
                }
            }
            List::Loading { .. } => "Loading sessions…",
            List::Idle | List::Error { .. } => "Sessions unavailable · Press r to retry",
            List::Loaded { partial: true, .. } if !self.query.borrow().is_empty() => {
                "Partial list · Session may still be loading"
            }
            List::Loaded { .. } if self.query.borrow().is_empty() => "No sessions",
            List::Loaded { .. } => "No matching sessions",
        };
        line(message, theme.text.muted);
    }
}
