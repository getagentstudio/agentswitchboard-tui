//! Reconcile the Home directory once per settled generation on the UI thread.
use agentstudio_link_core::LinkClock;
use agstui_driving_core::SessionListViewState;
use agstui_opencode_transport::SwitchboardTransport;
use agstui_switchboard_plugin::PluginHandle;
use opencode_tui::{Route, Tui};
use opentui::app::TaskHandle;
use std::{cell::RefCell, rc::Rc, sync::Arc, time::Duration};

enum Directory {
    Focused,
    Pending,
    Failed(u64),
    Ready(u64),
}

fn directory(transport: &SwitchboardTransport) -> Directory {
    transport.read_chat(|core, _, _, _, _, focused| {
        if focused.is_some() {
            return Directory::Focused;
        }
        match core.session_list() {
            SessionListViewState::Error { generation, .. } => Directory::Failed(*generation),
            SessionListViewState::Loaded { generation, .. } => Directory::Ready(*generation),
            SessionListViewState::Loading { .. } | SessionListViewState::Idle => Directory::Pending,
        }
    })
}

#[derive(Default)]
pub(super) struct DirectoryRecovery {
    pending: Rc<RefCell<Option<(u64, TaskHandle)>>>,
    refreshed: Option<u64>,
    recovering: bool,
}

impl DirectoryRecovery {
    fn cancel(&self) {
        if let Some((_, task)) = self.pending.take() {
            task.abort();
        }
    }

    pub(super) fn reconcile(
        &mut self,
        tui: &Tui,
        transport: &Arc<SwitchboardTransport>,
        clock: &dyn LinkClock,
        handle: &PluginHandle,
    ) {
        match directory(transport) {
            Directory::Failed(generation) => {
                self.recovering = true;
                if self
                    .pending
                    .borrow()
                    .as_ref()
                    .is_some_and(|(id, _)| *id == generation)
                {
                    return;
                }
                self.cancel();
                let pending = self.pending.clone();
                let transport = transport.clone();
                let handle = handle.clone();
                let wait = clock.sleep_until(clock.now().after(Duration::from_secs(3)));
                let task = tui.app.spawn(wait, move |_, ()| {
                    pending.take();
                    if matches!(directory(&transport), Directory::Failed(id) if id == generation) {
                        handle.retry_sessions();
                    }
                });
                self.pending.replace(Some((generation, task)));
            }
            Directory::Ready(generation) => {
                self.cancel();
                let recovered = std::mem::take(&mut self.recovering);
                if self.refreshed != Some(generation)
                    && matches!(*tui.route(), Route::Home)
                    && (recovered
                        || (tui.local.agent().is_none() && transport.home_target().is_some()))
                {
                    self.refreshed = Some(generation);
                    let location = opencode_tui::features::location::active(tui);
                    SwitchboardTransport::prepare_catalog(&tui.data, &location);
                    drop(opencode_tui::prompt::metadata::sync(&tui.data, &location));
                    crate::shell_assembly::home_location(tui, transport);
                }
            }
            Directory::Pending => self.cancel(),
            Directory::Focused => {
                self.cancel();
                self.recovering = false;
            }
        }
    }
}

impl Drop for DirectoryRecovery {
    fn drop(&mut self) {
        self.cancel();
    }
}
