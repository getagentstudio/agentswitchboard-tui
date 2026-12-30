//! One displayed hold belongs to exactly one async send. Superseded reads
//! cannot clear a newer hold or submit after an edit or Escape.
use agstui_opencode_transport::SwitchboardTransport;
use agstui_switchboard_plugin::PluginHandle;
use opencode_tui::{Route, Tui};
use opentui::{app::HandlerId, keymap::Disposer};
use std::{
    rc::{Rc, Weak},
    sync::Arc,
};

pub(super) struct PromptWait {
    pub text: String,
    session: Option<String>,
    ticket: Arc<()>,
    handle: PluginHandle,
    window: Weak<Tui>,
    handlers: Vec<HandlerId>,
    _route: Disposer,
}

impl PromptWait {
    pub fn begin(
        ui: &Tui,
        source: &SwitchboardTransport,
        handle: &PluginHandle,
        text: String,
    ) -> Rc<Self> {
        let session = match &*ui.route() {
            Route::Session { id } => Some(id.as_str().to_owned()),
            _ => None,
        };
        let ticket = handle
            .state()
            .show_prompt_wait(session.clone(), source.prompt_machine(session.as_deref()));
        Self::watch(ui, source, handle, text, session, ticket)
    }

    pub fn stopping(
        ui: &Tui,
        source: &SwitchboardTransport,
        handle: &PluginHandle,
        text: String,
        id: String,
    ) -> Rc<Self> {
        let ticket = handle.state().show_stop_wait(id.clone());
        Self::watch(ui, source, handle, text, Some(id), ticket)
    }

    fn watch(
        ui: &Tui,
        source: &SwitchboardTransport,
        handle: &PluginHandle,
        text: String,
        session: Option<String>,
        ticket: Arc<()>,
    ) -> Rc<Self> {
        Rc::new_cyclic(|weak: &Weak<Self>| {
            let key = weak.clone();
            let paste = weak.clone();
            // Home reconciles the full draft at replay, including edits followed by undo.
            let mut handlers = if session.is_some() {
                vec![
                    ui.app.on_key_capture(move |cx, _| {
                        let current = key.clone();
                        cx.app().defer(move |_| Self::check(&current));
                    }),
                    ui.app.on_paste(move |cx, _| {
                        let current = paste.clone();
                        cx.app().defer(move |_| Self::check(&current));
                    }),
                ]
            } else {
                Vec::new()
            };
            if let Some(id) = session.clone() {
                let client = source.clone();
                let current = weak.clone();
                handlers.push(
                    ui.app
                        .on_message(move |_, _: &crate::desktop_actions::Refresh| {
                            if let Some(hold) = current.upgrade()
                                && hold.active()
                                && let Some(reason) = client.prompt_loss_reason(Some(&id))
                                && let Some(ui) = hold.window.upgrade()
                                && hold.finish()
                                && !ui.dialogs.is_open()
                                && ui
                                    .textarea
                                    .borrow()
                                    .as_ref()
                                    .is_some_and(|area| area.text() == hold.text)
                            {
                                crate::toast_notices::show_error(&ui, reason);
                            }
                        }),
                );
            }
            let route = ui.route();
            let window = ui.weak();
            let pending = weak.clone();
            let leave = ui.keymap.keymap().on_state(move || {
                if window.upgrade().is_none_or(|ui| {
                    ui.dialogs.is_open() || !crate::host_commands::at_place(&ui, &route)
                }) && let Some(hold) = pending.upgrade()
                    && hold.session.is_some()
                    && hold.finish()
                {
                    hold.explain(&hold.text, "Not sent: the wait ended. Press Enter again.");
                }
            });
            Self {
                text,
                session,
                ticket,
                window: ui.weak(),
                handle: handle.clone(),
                handlers,
                _route: leave,
            }
        })
    }
    fn check(weak: &Weak<Self>) {
        if let Some(hold) = weak.upgrade()
            && let Some(ui) = hold.window.upgrade()
            && !ui
                .textarea
                .borrow()
                .as_ref()
                .is_some_and(|a| a.text() == hold.text)
            && hold.finish()
            && let Some(area) = ui.textarea.borrow().as_ref()
        {
            hold.explain(
                &area.text(),
                "Not sent: the text changed. Press Enter again.",
            );
        }
    }
    fn explain(&self, text: &str, message: &str) {
        self.handle
            .state()
            .explain_prompt(self.session.clone(), text, message);
    }
    pub fn active(&self) -> bool {
        self.handle.state().waiting_for_prompt(&self.ticket)
    }
    pub fn finish(&self) -> bool {
        self.handle.state().end_prompt_wait(Some(&self.ticket))
    }
}
impl Drop for PromptWait {
    fn drop(&mut self) {
        self.finish();
        if let Some(ui) = self.window.upgrade() {
            for handler in self.handlers.drain(..) {
                ui.app.remove_handler(handler);
            }
        }
    }
}
