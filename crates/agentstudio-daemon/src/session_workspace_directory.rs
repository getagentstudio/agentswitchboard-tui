//! Which workspace each session on this Mac belongs to, so the daemon admits
//! a read only under a ticket that grants that workspace (R2).
//!
//! Named stand-in: no Router read discloses a session's workspace (the read
//! contract at codex-router 43cb9f7dc names none), and the daemon may not
//! ask Central per read. Until an owner on the session's Mac publishes this
//! table, the daemon is given it. A session it does not list is admitted to
//! no remote reader (fail closed), as a local-only session must be.

use agentstudio_link_quiche::daemon_source::WorkspaceBinding;
use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError, RwLock};

use agentstudio_link_wire::SessionRef;
use workspace_capability_ticket::WorkspaceId;

/// Answers which workspace a session belongs to, if any remote reader may
/// read it at all.
pub trait SessionWorkspaceDirectory: Send + Sync + 'static {
    fn workspace_of(&self, session: &SessionRef) -> Option<WorkspaceId>;
    /// A missing binding is conclusive only after a complete snapshot.
    fn follow_binding(&self, session: &SessionRef) -> WorkspaceBinding {
        WorkspaceBinding::Ready(self.workspace_of(session))
    }
    fn subscribe_changes(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
        None
    }
}

/// A fixed table of session ids to workspaces.
#[derive(Clone, Debug, Default)]
pub struct FixedSessionWorkspaces {
    by_session: BTreeMap<String, WorkspaceId>,
}

impl FixedSessionWorkspaces {
    pub fn new(by_session: BTreeMap<String, WorkspaceId>) -> Self {
        Self { by_session }
    }
}

impl SessionWorkspaceDirectory for FixedSessionWorkspaces {
    fn workspace_of(&self, session: &SessionRef) -> Option<WorkspaceId> {
        self.by_session.get(&session.session_id).copied()
    }
}

/// A table the daemon's launcher replaces whole when its config is reloaded (the staged
/// stand-in for an owner that publishes it). Each read sees one table, the old or the new.
#[derive(Clone, Debug, Default)]
pub struct ReplaceableSessionWorkspaces {
    current: Arc<RwLock<FixedSessionWorkspaces>>,
}

impl ReplaceableSessionWorkspaces {
    pub fn new(table: FixedSessionWorkspaces) -> Self {
        Self {
            current: Arc::new(RwLock::new(table)),
        }
    }

    /// Puts `table` in place of the current one for every read after this.
    pub fn replace(&self, table: FixedSessionWorkspaces) {
        *self.current.write().unwrap_or_else(PoisonError::into_inner) = table;
    }
}

impl SessionWorkspaceDirectory for ReplaceableSessionWorkspaces {
    fn workspace_of(&self, session: &SessionRef) -> Option<WorkspaceId> {
        self.current
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .workspace_of(session)
    }
}

#[cfg(test)]
#[path = "session_workspace_directory_test.rs"]
mod tests;
