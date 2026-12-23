//! Lookups over the listed sessions: which listed session an OpenCode session ID names,
//! and which Mac holds it.
use crate::{SwitchboardTransport, opencode_route_table::refusal, opencode_transport::Screen};
use adapter_api::transport::Response;
use agentstudio_gateway_contract::{
    session_contract::SessionRef, session_list_wire::ListedSession,
};
use agstui_driving_core::SessionListViewState;

impl SwitchboardTransport {
    pub(crate) fn listed(&self, id: &str) -> Result<(SessionRef, ListedSession), Response> {
        self.listed_on(&self.lock(), id)
    }

    /// The Mac `--machine` named for this session ID, when `--session` named it.
    fn pinned_machine(&self, id: &str) -> Option<&str> {
        let (session, machine) = self.launch_machine.as_ref()?;
        (session == id).then_some(machine.as_str())
    }

    pub(crate) fn listed_on(
        &self,
        state: &Screen,
        id: &str,
    ) -> Result<(SessionRef, ListedSession), Response> {
        let SessionListViewState::Loaded { sessions, .. } = state.core.session_list() else {
            return Err(refusal(409, "session list unavailable"));
        };
        let pinned = self.pinned_machine(id);
        let mut matches = sessions
            .iter()
            .filter(|s| s.session_id == id && pinned.is_none_or(|m| s.machine_id == m));
        let session = matches
            .next()
            .ok_or_else(|| refusal(404, "unknown session"))?;
        if matches.next().is_some() {
            return Err(refusal(409, "ambiguous session"));
        }
        let target = SessionRef {
            session_id: id.into(),
            endpoint: session
                .endpoint
                .clone()
                .ok_or_else(|| refusal(409, "missing session endpoint"))?,
        };
        if !target.is_valid() {
            return Err(refusal(400, "invalid session reference"));
        }
        Ok((target, session.clone()))
    }

    /// The Mac that holds the session OpenCode shows as `id`: the focused session's when the
    /// same ID is listed on several Macs, else the only listing. `None` when unknown.
    pub fn session_machine(&self, id: &str) -> Option<String> {
        let state = self.lock();
        let SessionListViewState::Loaded { sessions, .. } = state.core.session_list() else {
            return None;
        };
        let focused = state.focused.as_ref().filter(|t| t.session_id == id);
        let pinned = self.pinned_machine(id);
        let mut listed = sessions.iter().filter(|s| {
            s.session_id == id
                && focused.is_none_or(|t| s.endpoint.as_ref() == Some(&t.endpoint))
                && pinned.is_none_or(|m| s.machine_id == m)
        });
        let session = listed.next()?;
        listed.next().is_none().then(|| session.machine_id.clone())
    }
}

#[cfg(test)]
#[path = "session_catalog_test.rs"]
mod tests;
