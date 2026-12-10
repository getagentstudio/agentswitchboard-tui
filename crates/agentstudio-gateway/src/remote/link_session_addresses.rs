//! Which sessions on the link this gateway may read, and the link's name for each: the Router's
//! session id and the attachment generation the daemon puts in its read address.

use std::collections::HashMap;

use agentstudio_gateway_contract::session_contract::SessionRef;
use agentstudio_link_wire::SessionRef as LinkSessionRef;

/// Which session on the link a gateway target is.
pub trait LinkSessionAddresses: Send + Sync {
    /// The session on the link, or `None` when this gateway may not read `target`.
    fn link_session(&self, target: &SessionRef) -> Option<LinkSessionRef>;
    /// Every session this gateway may read: its target and its session on the link.
    fn readable_sessions(&self) -> Vec<(SessionRef, LinkSessionRef)>;
}

/// A fixed table of the sessions this gateway may read: the stand-in until Central's session
/// list names each session's attachment generation. A target not in it is denied.
#[derive(Clone, Debug, Default)]
pub struct FixedLinkSessions {
    sessions: HashMap<SessionRef, LinkSessionRef>,
}

impl FixedLinkSessions {
    pub fn new(sessions: impl IntoIterator<Item = (SessionRef, LinkSessionRef)>) -> Self {
        Self {
            sessions: sessions.into_iter().collect(),
        }
    }
}

impl LinkSessionAddresses for FixedLinkSessions {
    fn link_session(&self, target: &SessionRef) -> Option<LinkSessionRef> {
        self.sessions.get(target).cloned()
    }

    fn readable_sessions(&self) -> Vec<(SessionRef, LinkSessionRef)> {
        self.sessions
            .iter()
            .map(|(target, session)| (target.clone(), session.clone()))
            .collect()
    }
}
