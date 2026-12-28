//! A full fork receipt has no parent page pin. Never mix later source messages into the child.
use crate::SwitchboardTransport;
use agentstudio_gateway_contract::{
    session_contract::SessionRef, session_list_wire::ListedSession,
};
use agstui_projection::SanitizedText;
use serde_json::{Value, json};

pub(crate) struct ForkOrigin {
    pub(crate) parent: SessionRef,
    name: String,
}
impl ForkOrigin {
    pub fn row(&self, created: u64) -> Value {
        let line = format!(
            "Forked from {}. The agent knows everything said there up to that point.",
            self.name
        );
        json!({"id":"switchboard:fork-origin","type":"system","text":line,"description":line,"time":{"created":created}})
    }
}
impl SwitchboardTransport {
    pub(crate) fn remember_fork(&self, parent: &SessionRef, child: SessionRef) {
        let mut screen = self.lock();
        let name = screen
            .names
            .known(parent)
            .map(str::to_owned)
            .or_else(|| {
                self.listed_on(&screen, &parent.session_id)
                    .ok()
                    .filter(|(source, _)| source == parent)
                    .map(|(_, row)| row.title)
            })
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| parent.session_id.clone());
        let name = SanitizedText::sanitize(&name)
            .as_str()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        screen.forks.insert(
            child,
            ForkOrigin {
                parent: parent.clone(),
                name,
            },
        );
    }
    pub fn can_open_fork(&self, child: &SessionRef) -> bool {
        self.listed(&child.session_id)
            .is_ok_and(|(t, _)| t == *child)
    }
    pub fn fork_parent(&self) -> Option<ListedSession> {
        let screen = self.lock();
        let child = screen.focused.as_ref()?;
        let origin = screen.forks.get(child)?;
        let (target, row) = self.listed_on(&screen, &origin.parent.session_id).ok()?;
        (target == origin.parent).then_some(row)
    }
}
