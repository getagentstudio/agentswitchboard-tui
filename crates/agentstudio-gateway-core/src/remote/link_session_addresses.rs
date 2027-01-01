//! Which sessions on the link this gateway may read, and the link's name for each: the Router's
//! session id and the attachment generation the daemon puts in its read address.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, PoisonError, RwLock};

use crate::session::gateway_scope::SessionEndpointResolver;
use crate::session::session_source::SessionSourceError;
use agentstudio_gateway_contract::session_contract::SessionRef;
use agentstudio_gateway_contract::session_list_wire::ListedSession;
use agentstudio_link_wire::SessionRef as LinkSessionRef;
use agentstudio_link_wire::wire_messages::MAX_SESSION_ID_BYTES;
use approval_request_protocol::CentralSessionId;
use central_link_protocol::person_link_rpc::PersonSessionSummary;
use workspace_ids::MachineId;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum DirectoryLoadState {
    Loading,
    Partial,
    #[default]
    Complete,
    Stale {
        was_complete: bool,
    },
    Failed,
}

impl DirectoryLoadState {
    pub(super) fn has_complete_walk(self) -> bool {
        matches!(self, Self::Complete | Self::Stale { was_complete: true })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AddressLookup {
    Known(LinkSessionRef),
    DirectoryLoading,
    Denied,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CentralAnchorUpdate {
    /// Unfiltered complete walk: replace all anchors with this walk's kept Central rows.
    Replace,
    /// Unfiltered catch-up that bridged back to `central_seen` or reached the end: extend anchors.
    Extend,
    /// Filtered search or truncated walk that did not bridge back: leave anchors unchanged.
    Keep,
}

#[derive(Debug, Default)]
struct Directory {
    sessions: HashMap<SessionRef, AddressedSession>,
    rows: Vec<ListedSession>,
    central_seen: HashSet<(MachineId, String)>,
    state: DirectoryLoadState,
    published: tokio::sync::watch::Sender<()>,
    removed: HashSet<SessionRef>,
    // Confirmed local mutations that raced the outstanding Central walk.
    changed: HashSet<SessionRef>,
}

/// Which session on the link a gateway target is.
pub trait LinkSessionAddresses: Send + Sync {
    /// Subscribe only while this address is unresolved during the bounded initial walk.
    fn pending_address(&self, _target: &SessionRef) -> Option<tokio::sync::watch::Receiver<()>> {
        None
    }

    fn resolve(&self, target: &SessionRef) -> Result<LinkSessionRef, SessionSourceError> {
        self.link_session(target).ok_or(SessionSourceError::Denied)
    }
    fn record_ending(&self, _parent: &SessionRef, _ending: &serde_json::Value, _now_ms: u64) {}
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

/// The sessions this gateway may read as Central's person session list (`sessions/DEL-22`)
/// last named them: each session's current read address and attachment generation, so a read
/// names the attachment Central knows now. Shared between the session list, which refreshes
/// it, and the link source, which reads it.
#[derive(Clone, Debug, Default)]
pub struct ReplaceableLinkSessions {
    directory: Arc<RwLock<Directory>>,
}

/// One readable session and the machine whose link carries it.
#[derive(Clone, Debug)]
struct AddressedSession {
    /// Absent for a session the config named, until Central lists it.
    machine_id: Option<MachineId>,
    link: LinkSessionRef,
    central_session_id: Option<CentralSessionId>,
}

impl ReplaceableLinkSessions {
    /// A table starting from `seed` (the config's sessions, if it names any).
    pub fn new(seed: impl IntoIterator<Item = (SessionRef, LinkSessionRef)>) -> Self {
        Self {
            directory: Arc::new(RwLock::new(Directory {
                sessions: seed
                    .into_iter()
                    .map(|(target, link)| {
                        let addressed = AddressedSession {
                            machine_id: None,
                            central_session_id: None,
                            link,
                        };
                        (target, addressed)
                    })
                    .collect(),
                ..Directory::default()
            })),
        }
    }

    /// The machine whose link carries `target`, and the session on that link. None when this
    /// gateway may not read `target`, or knows it only from the config.
    pub fn machine_and_link_session(
        &self,
        target: &SessionRef,
    ) -> Option<(MachineId, LinkSessionRef)> {
        let sessions = self
            .directory
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let addressed = sessions.sessions.get(target)?;
        Some((addressed.machine_id.clone()?, addressed.link.clone()))
    }

    /// Takes Central's list for the far Mac at `endpoint`, whose machine is `machine_id`. Only
    /// that machine's sessions become targets. A `complete` list (unfiltered, no page after it)
    /// becomes the whole table; a partial one updates the sessions it names and leaves the
    /// rest. A session id the link cannot carry is left out.
    pub fn replace_from_summaries(
        &self,
        routes: &dyn SessionEndpointResolver,
        machine_id: &MachineId,
        summaries: &[PersonSessionSummary],
        complete: bool,
    ) {
        let anchors = if complete {
            CentralAnchorUpdate::Replace
        } else {
            CentralAnchorUpdate::Keep
        };
        self.replace_from_machines(
            routes,
            |machine| machine == machine_id,
            summaries,
            complete,
            None,
            anchors,
        );
    }

    /// As `replace_from_summaries`, for every machine `routes` serves. A partial list leaves
    /// one machine's session alone when it names another machine's of the same id.
    pub fn replace_from_routed_machines(
        &self,
        routes: &dyn SessionEndpointResolver,
        summaries: &[PersonSessionSummary],
        complete: bool,
    ) {
        let anchors = if complete {
            CentralAnchorUpdate::Replace
        } else {
            CentralAnchorUpdate::Keep
        };
        self.replace_from_machines(
            routes,
            |machine| routes.serves_machine(machine),
            summaries,
            complete,
            None,
            anchors,
        );
    }

    pub(super) fn replace_from_machines(
        &self,
        routes: &dyn SessionEndpointResolver,
        serves: impl Fn(&MachineId) -> bool,
        summaries: &[PersonSessionSummary],
        complete: bool,
        rows: Option<Vec<ListedSession>>,
        anchors: CentralAnchorUpdate,
    ) {
        let served: Vec<_> = summaries
            .iter()
            .filter(|summary| serves(&summary.read_address.machine_id))
            .collect();
        let listed = served
            .iter()
            .filter_map(|summary| {
                let session_id = summary.read_address.session_id.as_str().to_owned();
                let machine_id = &summary.read_address.machine_id;
                Some((
                    SessionRef {
                        endpoint: routes.endpoint_for(summary, machine_id)?,
                        session_id: session_id.clone(),
                    },
                    AddressedSession {
                        machine_id: Some(machine_id.clone()),
                        central_session_id: Some(summary.central_session_id.clone()),
                        link: LinkSessionRef {
                            session_id,
                            history: summary.attachment_generation.get(),
                        },
                    },
                ))
            })
            .filter(|(target, addressed)| {
                target.is_valid() && addressed.link.session_id.len() <= MAX_SESSION_ID_BYTES
            });
        let listed: HashMap<_, _> = listed.collect();
        let mut directory = self
            .directory
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let Directory {
            sessions,
            changed,
            removed,
            state,
            central_seen,
            ..
        } = &mut *directory;
        let seen: HashSet<_> = served
            .iter()
            .map(|summary| {
                let address = &summary.read_address;
                (&address.machine_id, address.session_id.as_str())
            })
            .collect();
        let anchor_pairs = || {
            seen.iter()
                .map(|&(machine, id)| ((*machine).clone(), id.to_owned()))
        };
        match anchors {
            CentralAnchorUpdate::Replace => *central_seen = anchor_pairs().collect(),
            CentralAnchorUpdate::Extend => central_seen.extend(anchor_pairs()),
            CentralAnchorUpdate::Keep => {}
        }
        for (target, address) in sessions.iter() {
            let named = address
                .machine_id
                .as_ref()
                .is_some_and(|machine| seen.contains(&(machine, target.session_id.as_str())));
            if (complete || named) && !listed.contains_key(target) && !changed.contains(target) {
                removed.insert(target.clone());
            }
        }
        removed.retain(|target| !listed.contains_key(target));
        let listed = listed
            .into_iter()
            .filter(|(target, _)| !changed.contains(target));
        if complete {
            sessions.retain(|target, _| changed.contains(target));
            sessions.extend(listed);

            *state = DirectoryLoadState::Complete;
        } else {
            // A named session can lose its route (for example when detached).
            // Only unseen sessions retain their previous attachment.

            sessions.retain(|target, addressed| {
                if changed.contains(target) {
                    return true;
                }
                let session_id = target.session_id.as_str();
                match &addressed.machine_id {
                    Some(machine_id) => !seen.contains(&(machine_id, session_id)),
                    None => !seen.iter().any(|(_, named)| *named == session_id),
                }
            });
            sessions.extend(listed);
        }
        // Publish both halves under one lock. A complete directory must never
        // expose the previous rows alongside a newly authorized address table.
        if let Some(rows) = rows {
            directory.publish_rows(rows, complete);
        }
        directory.published.send_replace(());
    }
}

impl ReplaceableLinkSessions {
    pub fn lookup_state(&self, target: &SessionRef) -> AddressLookup {
        let directory = self
            .directory
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(row) = directory.sessions.get(target) {
            AddressLookup::Known(row.link.clone())
        } else if directory.state == DirectoryLoadState::Complete
            || directory.removed.contains(target)
        {
            AddressLookup::Denied
        } else {
            AddressLookup::DirectoryLoading
        }
    }

    pub fn central_session_id(&self, target: &SessionRef) -> Option<CentralSessionId> {
        self.directory
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .sessions
            .get(target)?
            .central_session_id
            .clone()
    }

    pub fn upsert_created(
        &self,
        target: SessionRef,
        machine_id: MachineId,
        central_session_id: Option<CentralSessionId>,
    ) {
        self.record_created(target, machine_id, central_session_id, None, None);
    }

    pub(crate) fn record_created(
        &self,
        target: SessionRef,
        machine_id: MachineId,
        central_session_id: Option<CentralSessionId>,
        workspace_id: Option<String>,
        now_ms: Option<u64>,
    ) {
        if !target.is_valid() || target.session_id.len() > MAX_SESSION_ID_BYTES {
            return;
        }
        let mut directory = self
            .directory
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        directory.insert_created(target, machine_id, central_session_id, workspace_id, now_ms);
    }

    pub(super) fn start_loading(&self) {
        self.directory
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .state = DirectoryLoadState::Loading;
    }
    pub(super) fn begin_walk(&self) {
        self.directory
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .changed
            .clear();
    }
    pub(super) fn fail_walk(&self) {
        let mut directory = self
            .directory
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let was_complete = directory.state.has_complete_walk();
        directory.state = if was_complete || !directory.rows.is_empty() {
            DirectoryLoadState::Stale { was_complete }
        } else {
            DirectoryLoadState::Failed
        };
        directory.published.send_replace(());
    }
    pub(super) fn load_state(&self) -> DirectoryLoadState {
        self.directory
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .state
    }
    pub(super) fn cached(&self) -> (Vec<ListedSession>, DirectoryLoadState) {
        let directory = self
            .directory
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        (directory.rows.clone(), directory.state)
    }
    pub(super) fn known_addresses(&self) -> HashSet<(MachineId, String)> {
        self.directory
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .central_seen
            .clone()
    }
}

impl Directory {
    fn publish_rows(&mut self, mut rows: Vec<ListedSession>, complete: bool) {
        let protected: HashSet<_> = self
            .changed
            .iter()
            .filter_map(|target| {
                let machine = self.sessions.get(target)?.machine_id.as_ref()?;
                Some((machine.to_string(), target.session_id.clone()))
            })
            .collect();
        let changed = |row: &ListedSession| {
            protected.contains(&(row.machine_id.clone(), row.session_id.clone()))
        };
        rows.retain(|row| !changed(row));
        let mut seen: HashSet<_> = rows
            .iter()
            .map(|r| (r.machine_id.clone(), r.session_id.clone()))
            .collect();
        for row in &self.rows {
            if (!complete || changed(row))
                && seen.insert((row.machine_id.clone(), row.session_id.clone()))
            {
                rows.push(row.clone());
            }
        }
        self.rows = rows;
        // A one-page merge changes the rows it saw, not the coverage already
        // established by the initial walk. Only the walk above may evict unseen rows.
        self.state = if complete || self.state.has_complete_walk() {
            DirectoryLoadState::Complete
        } else {
            DirectoryLoadState::Partial
        };
    }
    fn insert_created(
        &mut self,
        target: SessionRef,
        machine: MachineId,
        central_session_id: Option<CentralSessionId>,
        workspace_id: Option<String>,
        registered_at_ms: Option<u64>,
    ) {
        let machine_id = machine.to_string();
        self.changed.insert(target.clone());
        self.removed.remove(&target);
        let address = self
            .sessions
            .entry(target.clone())
            .or_insert_with(|| AddressedSession {
                machine_id: Some(machine),
                central_session_id: None,
                link: LinkSessionRef {
                    session_id: target.session_id.clone(),
                    history: 1,
                },
            });
        if central_session_id.is_some() {
            address.central_session_id = central_session_id;
        }
        if !self
            .rows
            .iter()
            .any(|r| r.machine_id == machine_id && r.session_id == target.session_id)
        {
            self.rows.insert(
                0,
                ListedSession {
                    machine_id,
                    session_id: target.session_id,
                    endpoint: Some(target.endpoint),
                    workspace_id,
                    registered_at_ms,
                    session_state: Some("active".into()),
                    title: String::new(),
                    machine_label: None,
                },
            );
        }
        self.published.send_replace(());
    }
}

impl LinkSessionAddresses for ReplaceableLinkSessions {
    fn pending_address(&self, target: &SessionRef) -> Option<tokio::sync::watch::Receiver<()>> {
        // Subscribe under the same lock as publication so the first answer cannot be missed.
        let directory = self
            .directory
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        (directory.state == DirectoryLoadState::Loading
            && !directory.sessions.contains_key(target)
            && !directory.removed.contains(target))
        .then(|| directory.published.subscribe())
    }

    fn resolve(&self, target: &SessionRef) -> Result<LinkSessionRef, SessionSourceError> {
        match self.lookup_state(target) {
            AddressLookup::Known(link) => Ok(link),
            AddressLookup::DirectoryLoading => Err(SessionSourceError::Unavailable),
            AddressLookup::Denied => Err(SessionSourceError::Denied),
        }
    }
    fn record_ending(&self, parent: &SessionRef, ending: &serde_json::Value, now_ms: u64) {
        let mut directory = self
            .directory
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(machine) = directory
            .sessions
            .get(parent)
            .and_then(|a| a.machine_id.clone())
        else {
            return;
        };
        let row = directory.rows.iter_mut().find(|r| {
            r.session_id == parent.session_id && r.endpoint.as_ref() == Some(&parent.endpoint)
        });
        match ending.get("kind").and_then(serde_json::Value::as_str) {
            Some("archived") => {
                if let Some(row) = row {
                    row.session_state = Some("ended".into());
                    directory.changed.insert(parent.clone());
                }
            }
            Some("forked") => {
                let workspace = row.and_then(|r| r.workspace_id.clone());
                let Some(id) = ending
                    .pointer("/child/sessionId")
                    .and_then(serde_json::Value::as_str)
                else {
                    return;
                };
                let target = SessionRef {
                    endpoint: parent.endpoint.clone(),
                    session_id: id.into(),
                };
                if !target.is_valid() || target == *parent || id.len() > MAX_SESSION_ID_BYTES {
                    return;
                }
                let central = ending
                    .pointer("/child/centralSessionId")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|id| id.parse().ok());
                directory.insert_created(target, machine, central, workspace, Some(now_ms));
            }
            _ => {}
        }
    }

    fn link_session(&self, target: &SessionRef) -> Option<LinkSessionRef> {
        self.directory
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .sessions
            .get(target)
            .map(|addressed| addressed.link.clone())
    }

    fn readable_sessions(&self) -> Vec<(SessionRef, LinkSessionRef)> {
        self.directory
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .sessions
            .iter()
            .map(|(target, addressed)| (target.clone(), addressed.link.clone()))
            .collect()
    }
}

#[cfg(test)]
#[path = "link_session_addresses_test.rs"]
mod tests;

#[cfg(test)]
#[path = "link_session_addresses_hegel_test.rs"]
mod hegel_tests;
