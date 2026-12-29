//! OSC 7577: the command that brings agstui back to what it shows after the terminal
//! restarts. OpenTUI resends the kept report whenever it regains the terminal, and OpenCode's
//! `app.exit` clears it before quitting. A signal or a lost terminal leaves it in place.
use agstui_opencode_transport::SwitchboardTransport;
use opencode_tui::Route;
use opentui::app::App;
use std::{cell::RefCell, sync::Arc};
use uuid::{Uuid, Variant, Version};

const COMMAND: &str = "agstui";

/// `raw` when it is a canonical UUID of one of `versions`, the only form the launcher accepts.
fn launcher_id(raw: &str, versions: &[Version]) -> Option<String> {
    let id = Uuid::parse_str(raw).ok()?;
    (id.get_variant() == Variant::RFC4122
        && id.get_version().is_some_and(|v| versions.contains(&v))
        && id.to_string() == raw)
        .then(|| raw.to_owned())
}

/// `agstui [--machine <id>] --session <id>` for a session, `agstui [--workspace <id>]` at home,
/// or `None` to keep the last report (plugin routes). `machine_of` names the Mac holding a
/// session. A session the launcher could not name reports home rather than a command that would
/// refuse to start.
fn resume_command(
    route: &Route,
    workspace: Option<&str>,
    machine_of: impl Fn(&str) -> Option<String>,
) -> Option<Vec<String>> {
    let command = || std::iter::once(COMMAND.to_owned());
    let home = || {
        let workspace = workspace
            .into_iter()
            .flat_map(|w| ["--workspace".into(), w.to_owned()]);
        command().chain(workspace).collect()
    };
    let id = match route {
        Route::Home => return Some(home()),
        Route::Session { id } if id.as_str() != "dummy" => id.as_str(),
        _ => return None,
    };
    let Some(session) = launcher_id(id, &[Version::Random, Version::SortRand]) else {
        return Some(home());
    };
    let machine = machine_of(id).and_then(|m| launcher_id(&m, &[Version::SortRand]));
    let machine = machine.into_iter().flat_map(|m| ["--machine".into(), m]);
    let session = ["--session".into(), session];
    Some(command().chain(machine).chain(session).collect())
}

pub(crate) struct ResumeReport {
    transport: Arc<SwitchboardTransport>,
    /// Where the launcher started, so the resumed command runs there too.
    cwd: Option<String>,
    workspace: Option<String>,
    sent: RefCell<Vec<String>>,
}

impl ResumeReport {
    pub(crate) fn new(
        transport: Arc<SwitchboardTransport>,
        cwd: Option<String>,
        workspace: Option<String>,
    ) -> Self {
        Self {
            transport,
            cwd,
            workspace,
            sent: RefCell::default(),
        }
    }

    /// Reports the command for `route` unless the terminal already has it.
    pub(crate) fn sync(&self, app: &App, route: &Route) {
        let mapped;
        let route = if let Route::Session { id } = route {
            mapped = self
                .transport
                .real_id(id.as_str())
                .map_or(Route::Home, |id| Route::Session { id: id.into() });
            &mapped
        } else {
            route
        };
        let machine_of = |id: &str| self.transport.session_machine(id);
        let Some(argv) = resume_command(route, self.workspace.as_deref(), machine_of) else {
            return;
        };
        if *self.sent.borrow() == argv {
            return;
        }
        let words: Vec<&str> = argv.iter().map(String::as_str).collect();
        // OpenTUI keeps a report it could not queue yet and sends it when it gets the terminal.
        let sent = app.set_program_resume(&words, self.cwd.as_deref());
        *self.sent.borrow_mut() = if matches!(sent, Ok(true)) {
            argv
        } else {
            Vec::new()
        };
    }
}

#[cfg(test)]
#[path = "resume_report_test.rs"]
mod tests;
