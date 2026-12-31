//! One signed-out wait per shell, owned by the UI's refresh subscription.
use agentstudio_link_core::LinkClock;
use agstui_driving_core::SessionListViewState;
use agstui_opencode_transport::SwitchboardTransport;
use agstui_switchboard_plugin::PluginHandle;
use opencode_tui::{Route, Tui};
use opentui::app::TaskHandle;
use std::{cell::RefCell, rc::Rc, sync::Arc, time::Duration};

#[derive(Default)]
pub(super) struct LoginRecovery {
    pending: Rc<RefCell<Option<TaskHandle>>>,
    awaiting_login: bool,
}

impl LoginRecovery {
    fn cancel(&self) {
        if let Some(task) = self.pending.take() {
            task.abort();
        }
    }

    pub(super) fn schedule_login_recovery(
        &mut self,
        tui: &Tui,
        transport: &Arc<SwitchboardTransport>,
        clock: &dyn LinkClock,
        handle: &PluginHandle,
    ) {
        if !transport.session_list_needs_login() {
            self.cancel();
            // Refreshes from other sources can arrive while the list is loading.
            if self.awaiting_login {
                let loaded = transport.with_driving_core(|core| match core.session_list() {
                    SessionListViewState::Loading { .. } => None,
                    SessionListViewState::Loaded { .. } => Some(true),
                    SessionListViewState::Idle | SessionListViewState::Error { .. } => Some(false),
                });
                let Some(loaded) = loaded else { return };
                self.awaiting_login = false;
                if loaded && matches!(*tui.route(), Route::Home) {
                    let location = opencode_tui::features::location::active(tui);
                    SwitchboardTransport::prepare_catalog(&tui.data, &location);
                    drop(opencode_tui::prompt::metadata::sync(&tui.data, &location));
                }
            }
            return;
        }
        self.awaiting_login = true;
        if self.pending.borrow().is_some() {
            return;
        }
        let pending = self.pending.clone();
        let transport = transport.clone();
        let handle = handle.clone();
        let wait = clock.sleep_until(clock.now().after(Duration::from_secs(3)));
        let task = tui.app.spawn(wait, move |_, ()| {
            pending.take();
            if transport.session_list_needs_login() {
                handle.retry_sessions();
            }
        });
        self.pending.replace(Some(task));
    }
}

impl Drop for LoginRecovery {
    fn drop(&mut self) {
        self.cancel();
    }
}
