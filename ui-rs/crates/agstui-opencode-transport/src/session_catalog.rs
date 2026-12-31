//! Lookups over the listed sessions: which listed session an OpenCode session ID names,
//! and which Mac holds it.
use crate::session_names::{NameSource, first_prompt};
use crate::{SwitchboardTransport, opencode_route_table::refusal, opencode_transport::Screen};
use adapter_api::transport::Response;
use agentstudio_gateway_contract::{
    session_contract::SessionRef, session_list_wire::ListedSession,
};
use agstui_driving_core::SessionListViewState;

impl Screen {
    // A directory refresh is discovery. Only the row that actually supplied
    // this accepted focus can stand in for it during a failed or incomplete read.
    pub(crate) fn focused_row(&self, id: &str) -> Option<&ListedSession> {
        let target = self
            .focused
            .as_ref()
            .filter(|target| target.session_id == id)?;
        if self
            .attachment
            .as_ref()
            .is_some_and(|a| a.target != *target || a.projection.revoked())
        {
            return None;
        }
        self.selection
            .last
            .as_ref()
            .filter(|row| row.session_id == id && row.endpoint.as_ref() == Some(&target.endpoint))
    }

    pub(crate) fn action_block(&self, target: &SessionRef) -> Option<&'static str> {
        if self.is_archived(target) {
            return Some("This session is archived.");
        }
        if let Some(a) = self
            .attachment
            .as_ref()
            .filter(|a| a.target == *target && a.projection.revoked())
        {
            return Some(if a.removed_from_directory {
                "This chat isn't available to you any more."
            } else {
                "This chat can't be read right now. Trying again."
            });
        }
        self.selection.send_block(target)
    }

    pub(crate) fn listed_info(&self, session: &ListedSession) -> serde_json::Value {
        let mut info = crate::opencode_transport::session_info(
            session,
            session.endpoint.as_ref().and_then(|endpoint| {
                self.chats.get(&SessionRef {
                    session_id: session.session_id.clone(),
                    endpoint: endpoint.clone(),
                })
            }),
        );
        if let Some(target) = &self.focused
            && target.session_id == session.session_id
            && session.endpoint.as_ref() == Some(&target.endpoint)
        {
            if let Some(title) = self.known(target)
                && let Some(field) = info.get_mut("title")
            {
                *field = title.into();
            }
            if let Some(a) = self
                .attachment
                .as_ref()
                .filter(|a| &a.target == target && !a.projection.revoked())
            {
                a.labels.usage.totals.write_session(&mut info);
            }
            self.selection.describe(target, &mut info);
            if let Some(directory) = info
                .pointer("/location/directory")
                .and_then(serde_json::Value::as_str)
            {
                let project = crate::session_folder::project_id(&session.machine_id, directory);
                if let Some(fields) = info.as_object_mut() {
                    fields.insert("projectID".into(), project.into());
                }
            }
        }
        info
    }
}

impl SwitchboardTransport {
    pub(crate) fn codex_disconnected(&self, id: &str) -> bool {
        let screen = self.lock();
        !screen.connection.relay_closed()
            && screen.focused.as_ref().is_some_and(|target| {
                target.session_id == id && screen.selection.send_block(target).is_some()
            })
    }

    pub(crate) fn name_list(&self, state: &mut Screen, rows: &mut [ListedSession]) {
        for row in rows {
            let Some(endpoint) = row.endpoint.clone() else {
                continue;
            };
            let target = SessionRef {
                endpoint,
                session_id: row.session_id.clone(),
            };
            let _ = state
                .chats
                .entry(target.clone())
                .or_default()
                .title
                .learn(NameSource::Reported(&row.title));
            if let Some(name) = state.known(&target) {
                row.title = name.to_owned();
            }
        }
    }

    pub(crate) fn learn_name(
        &self,
        state: &mut Screen,
        target: &SessionRef,
        source: NameSource<'_>,
    ) -> bool {
        let Some(title) = state
            .chats
            .entry(target.clone())
            .or_default()
            .title
            .learn(source)
        else {
            return false;
        };
        state.core.apply_confirmed_title(target, &title);
        // The first prompt names the provisional chat. Its creation event carries
        // this title, so never send a rename for an id the host has not seen.
        if state
            .selection
            .alias
            .as_ref()
            .is_some_and(|(_, created)| created == target)
        {
            return true;
        }
        self.emit(
            "session.renamed",
            serde_json::json!({"sessionID":target.session_id,"title":title}),
        );
        true
    }

    pub(crate) fn name_from_history(&self, state: &mut Screen) -> bool {
        let Some(a) = state.attachment.as_ref() else {
            return false;
        };
        if state
            .chats
            .get(&a.target)
            .is_some_and(|chat| chat.title.has_prompt())
        {
            return false;
        }
        let text = a
            .first_window
            .as_ref()
            .and_then(|w| first_prompt(&w.messages))
            .or_else(|| first_prompt(&a.projection));
        let Some(text) = text else {
            return false;
        };
        let target = a.target.clone();
        let line = text.lines().next().unwrap_or_default().to_owned();
        self.learn_name(state, &target, NameSource::Prompt(&line))
    }

    pub(crate) fn listed(&self, id: &str) -> Result<(SessionRef, ListedSession), Response> {
        self.listed_on(&self.lock(), id)
    }

    pub(crate) fn listed_reason(
        &self,
        id: &str,
    ) -> Result<(SessionRef, ListedSession), (u16, String)> {
        self.listed_on_reason(&self.lock(), id)
    }

    /// Resolves `session` only on `machine`, so a session with the same ID on another Mac is
    /// never opened in its place. Other sessions resolve as listed.
    pub fn with_launch_machine(mut self, session: Option<String>, machine: Option<String>) -> Self {
        self.set_launch_machine(session, machine);
        self
    }
    pub fn set_launch_machine(&mut self, session: Option<String>, machine: Option<String>) {
        self.launch_machine = session.zip(machine);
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
        self.listed_on_reason(state, id)
            .map_err(|(status, reason)| refusal(status, &reason))
    }

    pub(crate) fn listed_on_reason(
        &self,
        state: &Screen,
        id: &str,
    ) -> Result<(SessionRef, ListedSession), (u16, String)> {
        let SessionListViewState::Loaded { sessions, .. } = state.core.session_list() else {
            return Err((409, "session list unavailable".into()));
        };
        let pinned = self.pinned_machine(id);
        let mut matches = sessions
            .iter()
            .filter(|s| s.session_id == id && pinned.is_none_or(|m| s.machine_id == m));
        let session = matches
            .next()
            .ok_or_else(|| (404, "unknown session".into()))?;
        if matches.next().is_some() {
            return Err((409, "ambiguous session".into()));
        }
        let target = SessionRef {
            session_id: id.into(),
            endpoint: session
                .endpoint
                .clone()
                .ok_or_else(|| (409, "missing session endpoint".into()))?,
        };
        if !target.is_valid() {
            return Err((400, "invalid session reference".into()));
        }
        Ok((target, session.clone()))
    }

    /// Native navigation mounts the transcript before waiting for this independent read.
    pub async fn load_focused_choices(&self, id: &str) {
        let (target, probe) = {
            let state = self.lock();
            let Some(target) = state.focused.as_ref().filter(|t| t.session_id == id) else {
                return;
            };
            (
                target.clone(),
                // The page and editor share the first probe, including a confirmed
                // driving block. A failed read must not swallow a picker retry.
                (state.selection.awaiting_codex(target)
                    || state.selection.send_block(target).is_some())
                .then(|| state.selection.codex_probe.clone()),
            )
        };
        if let Some(probe) = probe {
            probe
                .get_or_init(|| self.refresh_choices(target, true))
                .await;
        } else {
            self.refresh_choices(target, true).await;
        }
        {
            let screen = self.lock();
            if let Some(a) = screen.attachment.as_ref()
                && a.target.session_id == id
                && screen.selection.listed_codex(&a.target)
                && screen.action_block(&a.target).is_none()
                && !screen.connection.relay_closed()
                && a.projection.as_of().is_some()
                && !a.projection.revoked()
                && self.attached.borrow().is_none()
            {
                self.attached
                    .send_replace(Some((screen.generation, a.target.clone())));
            }
        }
        self.notify_change();
    }

    // Home depends on the directory. An accepted chat depends on its attachment.
    pub fn admission_notice(&self) -> Option<(String, &'static str)> {
        let screen = self.lock();
        let a = screen
            .attachment
            .as_ref()
            .filter(|a| a.projection.revoked())?;
        Some((a.target.session_id.clone(), screen.action_block(&a.target)?))
    }

    pub fn prompt_loss_reason(&self, session: Option<&str>) -> Option<String> {
        if let Some(reason) = session.and_then(|id| self.send_block(id)) {
            return Some(reason.into());
        }
        let connection = self.connection();
        if connection.relay_closed() || (session.is_some() && !connection.live()) {
            return Some(crate::DISCONNECTED.into());
        }
        let missing = {
            let state = self.lock();
            if let Some(id) = session
                && state.focused_row(id).is_some()
            {
                return None;
            }
            match state.core.session_list() {
                SessionListViewState::Loaded { sessions, .. } => match session {
                    Some(id) => !sessions.iter().any(|row| {
                        row.session_id == id
                            && state.focused.as_ref().is_none_or(|target| {
                                target.session_id == id
                                    && row.endpoint.as_ref() == Some(&target.endpoint)
                            })
                    }),
                    None => {
                        let last = state.selection.last.as_ref();
                        if let Some(machines) = &state.selection.machines {
                            !machines.iter().any(|machine| {
                                machine.reachable
                                    && last.is_none_or(|row| row.machine_id == machine.machine_id)
                            })
                        } else {
                            last.is_some_and(|last| {
                                !sessions.iter().any(|row| row.machine_id == last.machine_id)
                            })
                        }
                    }
                },
                SessionListViewState::Error { .. } => true,
                _ => false,
            }
        };
        missing.then(|| {
            self.catalog_notice()
                // A metadata read can finish after the Home Mac disappeared.
                // Its generic failure says less than the directory already did.
                .filter(|reason| session.is_some() || reason != crate::READ_FAILED)
                .unwrap_or_else(|| crate::DISCONNECTED.into())
        })
    }

    pub fn home_target(&self) -> Option<crate::HomeTarget> {
        let state = self.lock();
        let home = self.home_context_on(&state)?;
        let folder = home.folder.or_else(|| {
            let cache = state.selection.home.as_ref()?;
            if home.machine != cache.machine
                || home.workspace.as_ref() != Some(&cache.workspace)
                || home.endpoint != cache.endpoint
            {
                return None;
            }
            cache.first_folder.clone()
        });
        Some(crate::HomeTarget {
            origin: state
                .selection
                .last
                .as_ref()
                .map(|row| row.session_id.clone()),
            chosen_workspace: state.selection.workspace.clone(),
            chosen_folder: state.selection.folder.clone(),
            machine: home.machine,
            endpoint: home.endpoint,
            workspace: home.workspace,
            folder,
        })
    }

    // An invalidated read still exposes its old rows. Join both new reads
    // before the editor resolves a Home selection from them.
    pub fn read_home_choices(
        data: &opencode_store::Data,
        location: &opencode_store::location::Location,
    ) -> impl Future<Output = bool> + Send + use<> {
        use opencode_store::location::Catalog;
        let reads = [Catalog::Agent, Catalog::Model, Catalog::Provider].map(|part| {
            data.catalog_invalidate(part, Some(location));
            data.catalog_sync(part, Some(location))
        });
        async move {
            let mut complete = true;
            for read in reads {
                complete &= read.await.is_ok();
            }
            complete
        }
    }

    /// Force one coherent set of local reads before switching from Home.
    /// The folder can be shared by several tabs with different agent choices.
    pub fn prepare_catalog(
        data: &opencode_store::Data,
        location: &opencode_store::location::Location,
    ) {
        use opencode_store::location::Catalog;
        for part in [
            Catalog::Agent,
            Catalog::Model,
            Catalog::Provider,
            Catalog::Command,
            Catalog::Skill,
        ] {
            data.catalog_invalidate(part, Some(location));
        }
    }

    // Only a change of focus can supersede the accepted row.
    pub async fn settled_focused_info(
        &self,
        id: &str,
    ) -> Option<adapter_api::generated::SessionInfo> {
        self.wait_for_focus(id).await;
        self.focused_info(id)
    }

    /// The authoritative selection and location before the session composer mounts.
    pub fn focused_info(&self, id: &str) -> Option<adapter_api::generated::SessionInfo> {
        let state = self.lock();
        let row = state.focused_row(id)?;
        serde_json::from_value(state.listed_info(row)).ok()
    }
    /// The Mac that holds the focused session or its only matching listing.
    pub fn session_machine(&self, id: &str) -> Option<String> {
        let state = self.lock();
        if let Some(row) = state.focused_row(id) {
            return Some(row.machine_id.clone());
        }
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

impl SwitchboardTransport {
    /// The directory is a snapshot. Hand the store one batch, outside the screen lock.
    pub fn publish_directory(&self, data: &opencode_store::Data) {
        use adapter_api::generated::V2Event;
        let rows = {
            let mut state = self.lock();
            if !std::mem::take(&mut state.directory_dirty) {
                return;
            }
            let agstui_driving_core::SessionListViewState::Loaded { sessions, .. } =
                state.core.session_list()
            else {
                return;
            };
            sessions
                .iter()
                .filter(|session| {
                    !state
                        .selection
                        .alias
                        .as_ref()
                        .is_some_and(|(_, actual)| actual.session_id == session.session_id)
                })
                .map(|session| state.listed_info(session))
                .collect::<Vec<_>>()
        };
        let batch = rows.into_iter().filter_map(|row| {
            let id = row.get("id")?.as_str()?;
            let title = row.get("title")?.as_str()?;
            let existing = data.read(|s| s.session(id).map(|info| info.title.clone()));
            let (kind, body) = match existing {
                Some(old) if old.as_deref() == Some(title) => return None,
                Some(_) => ("session.renamed", serde_json::json!({"sessionID":id,"title":title})),
                None => ("session.created", serde_json::json!({
                    "sessionID":id, "projectID":row.get("projectID"), "location":row.get("location"),
                    "slug":id, "title":title, "version":"1"
                })),
            };
            let event = self.event_value(kind, body, crate::UNREPORTED_FOLDER, self.clock.now_unix_ms());
            serde_json::from_value::<V2Event>(event).ok()
        }).collect::<Vec<_>>();
        if !batch.is_empty() {
            data.apply(batch);
        }
    }
    pub(crate) fn store_lagged(&self) {
        self.update_screen(|state| {
            state.directory_dirty = true;
            if let Some(a) = state.attachment.as_mut() {
                a.replace_history = true;
                state.store_lagged = true;
            }
        });
    }
    pub fn take_store_lag(&self, id: &str) -> Option<bool> {
        let mut state = self.lock();
        let a = state.attachment.as_ref()?;
        if a.target.session_id != id
            || !state.connection.live()
            || !state.store_lagged
            || a.projection.revoked()
        {
            return None;
        }
        let running = a.projection.running_turn_id().is_some();
        state.store_lagged = false;
        Some(running)
    }
}

pub(crate) fn archived_targets(rows: &[ListedSession]) -> impl Iterator<Item = SessionRef> {
    rows.iter()
        .filter(|s| s.session_state.as_deref() == Some("ended"))
        .filter_map(|s| {
            Some(SessionRef {
                endpoint: s.endpoint.clone()?,
                session_id: s.session_id.clone(),
            })
        })
}
