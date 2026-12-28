//! OpenCode project identity for a session on its selected Mac.
pub(crate) const UNKNOWN_PROJECT: &str = "unknown-folder";

pub(crate) fn project_id(machine: &str, folder: &str) -> String {
    if machine.is_empty() || !folder.starts_with('/') || folder == UNREPORTED_FOLDER {
        return UNKNOWN_PROJECT.into();
    }
    // JSON encodes both components reversibly even when a name contains separators.
    serde_json::json!([folder, machine]).to_string()
}

/// OpenCode draws a path inside a session's folder relative to it. No real path is inside this
/// one, so every path is drawn whole.
pub const UNREPORTED_FOLDER: &str = "/session folder not reported";

/// Where OpenCode starts the reader's own editor. It takes this folder only when it isn't
/// written `/`.
pub(crate) const PROJECT_FOLDER: &str = "/.";

use crate::{
    SwitchboardTransport, client_catalog::denied, opencode_route_table::json_response,
    opencode_transport::Reply,
};
use serde_json::json;
use std::collections::BTreeSet;

pub(crate) struct ProjectList {
    machine: String,
    workspace: String,
    folders: BTreeSet<String>,
    truncated: bool,
}

fn valid_folder(folder: &str) -> bool {
    folder.starts_with('/')
        && folder != UNREPORTED_FOLDER
        && !folder.chars().any(char::is_control)
        && !folder.split('/').any(|part| part == "..")
}

impl SwitchboardTransport {
    pub(crate) async fn projects(&self) -> Reply {
        let home = self
            .home_context()
            .ok_or_else(|| denied("Choose a Mac first."))?;
        let workspace = home
            .workspace
            .as_deref()
            .ok_or_else(|| denied("Choose a workspace with /folder."))?;
        let read = {
            let mut state = self.lock();
            state.selection.project_read = state.selection.project_read.wrapping_add(1);
            state.selection.project_read
        };
        let options = self
            .start_options(&home, workspace)
            .await
            .map_err(|reason| denied(&reason))?;
        let folders: BTreeSet<_> = options
            .folders
            .into_iter()
            .filter(|path| valid_folder(path))
            .collect();
        // Equal activity keeps insertion order in OpenCode. No project times are reported.
        let rows: Vec<_> = folders
            .iter()
            .map(|folder| {
                json!({
                    "id":project_id(&home.machine,folder),"canonical":folder,"sandboxes":[],
                    "time":{"created":0,"updated":0,"active":0}
                })
            })
            .collect();
        let mut state = self.lock();
        if state.selection.project_read != read
            || !self.home_context_on(&state).is_some_and(|now| {
                now.machine == home.machine
                    && now.workspace == home.workspace
                    && now.endpoint == home.endpoint
            })
        {
            return Err(denied("The workspace changed. Open projects again."));
        }
        state.selection.projects = Some(ProjectList {
            machine: home.machine,
            workspace: workspace.to_owned(),
            folders,
            truncated: options.folders_truncated,
        });
        drop(state);
        Ok(json_response(200, json!(rows)))
    }

    // OpenCode caches project_sync across workspace changes. Replace the visible set
    // through local store events only. OpenCode hides a retired row by the presence
    // of archived. Zero encodes the absent time, just as for the other project times.
    pub fn publish_projects(
        &self,
        data: &opencode_store::Data,
        mut rows: Vec<adapter_api::generated::Project>,
    ) -> Result<bool, &'static str> {
        use adapter_api::generated::V2Event;
        let state = self.lock();
        let home = self.home_context_on(&state).ok_or("Choose a Mac first.")?;
        let list = state
            .selection
            .projects
            .as_ref()
            .filter(|list| {
                list.machine == home.machine
                    && Some(&list.workspace) == home.workspace.as_ref()
                    && list.folders.len() == rows.len()
                    && rows.iter().all(|row| {
                        list.folders.contains(row.canonical.as_str())
                            && row.id.0 == project_id(&home.machine, row.canonical.as_str())
                    })
            })
            .ok_or("The workspace changed. Open projects again.")?;
        let truncated = list.truncated;
        drop(state);
        let retired = data.read(|store| {
            store
                .projects()
                .into_iter()
                .filter(|old| !rows.iter().any(|row| row.id == old.id))
                .cloned()
                .collect::<Vec<_>>()
        });
        rows.extend(retired.into_iter().map(|mut row| {
            row.time.archived = Some(0);
            row
        }));
        let events = rows
            .into_iter()
            .map(|row| {
                serde_json::from_value::<V2Event>(self.event_value(
                    "project.updated",
                    json!(row),
                    UNREPORTED_FOLDER,
                    self.clock.now_unix_ms(),
                ))
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| "Could not read projects.")?;
        data.apply(events);
        Ok(truncated)
    }

    pub fn record_home(&self, at: opencode_store::Location) -> opencode_store::Location {
        self.lock().selection.last_home_directory = Some(at.directory.clone());
        at
    }

    pub fn observe_home(&self, directory: &str) -> Result<(), &'static str> {
        let mut state = self.lock();
        if state.selection.last_home_directory.as_deref() == Some(directory) {
            return Ok(());
        }
        state.selection.last_home_directory = Some(directory.to_owned());
        if directory.is_empty() || directory == UNREPORTED_FOLDER {
            return Ok(());
        }
        let Some(home) = self.home_context_on(&state) else {
            return Err("Choose a Mac first.");
        };
        let Some(list) = &state.selection.projects else {
            return Err("Open projects again to choose a folder.");
        };
        if list.machine != home.machine
            || Some(&list.workspace) != home.workspace.as_ref()
            || !list.folders.contains(directory)
        {
            return Err("That folder is not listed for this Mac and workspace.");
        }
        let workspace = list.workspace.clone();
        self.commit_folder(state, workspace, directory.to_owned())
    }

    pub(crate) fn choose_folder(
        &self,
        workspace: String,
        folder: String,
    ) -> Result<(), &'static str> {
        self.commit_folder(self.lock(), workspace, folder)
    }

    fn commit_folder(
        &self,
        mut state: std::sync::MutexGuard<'_, crate::opencode_transport::Screen>,
        workspace: String,
        folder: String,
    ) -> Result<(), &'static str> {
        if !valid_folder(&folder) {
            return Err("Choose an absolute folder path.");
        }
        state.selection.workspace = Some(workspace);
        state.selection.folder = Some(folder);
        state.selection.home = None;
        state.selection.catalog_notice = None;
        drop(state);
        self.invalidate_lists();
        self.notify_change();
        Ok(())
    }
}

#[cfg(test)]
#[path = "session_folder_test.rs"]
mod tests;
