//! Which sessions on the link this gateway may read, and the link's name for each: the Router's
//! session id and the attachment generation the daemon puts in its read address.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, PoisonError, RwLock};

use crate::session::gateway_scope::SessionEndpointResolver;
use agentstudio_gateway_contract::session_contract::SessionRef;
use agentstudio_link_wire::SessionRef as LinkSessionRef;
use agentstudio_link_wire::wire_messages::MAX_SESSION_ID_BYTES;
use central_link_protocol::person_link_rpc::PersonSessionSummary;
use workspace_ids::MachineId;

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

/// The sessions this gateway may read as Central's person session list (`sessions/DEL-22`)
/// last named them: each session's current read address and attachment generation, so a read
/// names the attachment Central knows now. Shared between the session list, which refreshes
/// it, and the link source, which reads it.
#[derive(Clone, Debug, Default)]
pub struct ReplaceableLinkSessions {
    sessions: Arc<RwLock<HashMap<SessionRef, AddressedSession>>>,
}

/// One readable session and the machine whose link carries it.
#[derive(Clone, Debug)]
struct AddressedSession {
    /// Absent for a session the config named, until Central lists it.
    machine_id: Option<MachineId>,
    link: LinkSessionRef,
}

impl ReplaceableLinkSessions {
    /// A table starting from `seed` (the config's sessions, if it names any).
    pub fn new(seed: impl IntoIterator<Item = (SessionRef, LinkSessionRef)>) -> Self {
        Self {
            sessions: Arc::new(RwLock::new(
                seed.into_iter()
                    .map(|(target, link)| {
                        let addressed = AddressedSession {
                            machine_id: None,
                            link,
                        };
                        (target, addressed)
                    })
                    .collect(),
            )),
        }
    }

    /// The machine whose link carries `target`, and the session on that link. None when this
    /// gateway may not read `target`, or knows it only from the config.
    pub fn machine_and_link_session(
        &self,
        target: &SessionRef,
    ) -> Option<(MachineId, LinkSessionRef)> {
        let sessions = self.sessions.read().unwrap_or_else(PoisonError::into_inner);
        let addressed = sessions.get(target)?;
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
        self.replace_from_machines(routes, |machine| machine == machine_id, summaries, complete);
    }

    /// As `replace_from_summaries`, for every machine `routes` serves. A partial list leaves
    /// one machine's session alone when it names another machine's of the same id.
    pub fn replace_from_routed_machines(
        &self,
        routes: &dyn SessionEndpointResolver,
        summaries: &[PersonSessionSummary],
        complete: bool,
    ) {
        self.replace_from_machines(
            routes,
            |machine| routes.serves_machine(machine),
            summaries,
            complete,
        );
    }

    fn replace_from_machines(
        &self,
        routes: &dyn SessionEndpointResolver,
        serves: impl Fn(&MachineId) -> bool,
        summaries: &[PersonSessionSummary],
        complete: bool,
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
        let mut sessions = self
            .sessions
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if complete {
            *sessions = listed.collect();
        } else {
            // A named session can lose its route (for example when detached).
            // Only unseen sessions retain their previous attachment.
            let seen: HashSet<_> = served
                .iter()
                .map(|summary| {
                    let address = &summary.read_address;
                    (&address.machine_id, address.session_id.as_str())
                })
                .collect();
            sessions.retain(|target, addressed| {
                let session_id = target.session_id.as_str();
                match &addressed.machine_id {
                    Some(machine_id) => !seen.contains(&(machine_id, session_id)),
                    None => !seen.iter().any(|(_, named)| *named == session_id),
                }
            });
            sessions.extend(listed);
        }
    }
}

impl LinkSessionAddresses for ReplaceableLinkSessions {
    fn link_session(&self, target: &SessionRef) -> Option<LinkSessionRef> {
        self.sessions
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(target)
            .map(|addressed| addressed.link.clone())
    }

    fn readable_sessions(&self) -> Vec<(SessionRef, LinkSessionRef)> {
        self.sessions
            .read()
            .unwrap_or_else(PoisonError::into_inner)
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
