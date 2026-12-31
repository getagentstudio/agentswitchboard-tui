//! Native picker actions must refer to a row that still belongs to the painted list.
use crate::{PluginAction, PluginHandle, ScreenSnapshot};
use agentstudio_gateway_contract::session_list_wire::ListedSession;
use agstui_driving_core::SessionListViewState;
use opencode_plugin_abi::{Command, Setup, interact::Handled};

pub const NAME: &str = "switchboard.sessions";

pub fn register(setup: &mut Setup<'_>, handle: PluginHandle) {
    setup.command(
        Command::new(NAME)
            .title("Sessions")
            .palette()
            .slash("sessions")
            .aliases(["session", "resume", "continue"].map(String::from).to_vec()),
        move |_, _| {
            handle.state().send(PluginAction::ShowSessions);
            Handled::Consume
        },
    );
}

impl PluginHandle {
    pub fn picker_snapshot(&self) -> ScreenSnapshot {
        self.state().snapshot()
    }

    pub fn open_painted_session(&self, generation: u64, painted: &ListedSession) -> bool {
        let SessionListViewState::Loaded {
            generation: current,
            sessions,
            ..
        } = self.picker_snapshot().sessions
        else {
            return false;
        };
        if current != generation || !sessions.contains(painted) {
            return false;
        }
        self.state().send(PluginAction::Focus(painted.clone()));
        true
    }

    pub fn has_session_directory(&self) -> bool {
        matches!(
            self.picker_snapshot().sessions,
            SessionListViewState::Loaded { .. }
        )
    }

    pub fn retry_sessions(&self) {
        if matches!(
            self.picker_snapshot().sessions,
            SessionListViewState::Idle | SessionListViewState::Error { .. }
        ) {
            self.state().send(PluginAction::RefreshSessions);
        }
    }
}

#[cfg(test)]
#[path = "session_picker_surface_test.rs"]
mod tests;
