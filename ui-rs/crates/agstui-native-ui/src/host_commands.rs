//! Reuse the host declaration (including dynamic palette conditions and slash
//! aliases). The original bindings keep dispatching by the same command ID.
use opencode_tui::{Route, Tui, features::location};
use opentui::keymap::{Command, CommandQuery, Visibility};

pub(super) fn replace(ui: &Tui, action: Command<u32>) -> Command<u32> {
    let declared = ui.keymap.keymap().commands(&CommandQuery {
        names: Some(vec![action.name.clone()]),
        ..CommandQuery::visibility(Visibility::Registered)
    });
    let Some(host) = declared
        .iter()
        .find(|entry| entry.data.is_some() && entry.title.is_some())
    else {
        // Session commands are mounted lazily on windows opened on Home.
        return action;
    };
    let mut command = host.as_ref().clone();
    command.run = action.run;
    command
}

// OpenCode's clear::new_location is private. Resolve its location before
// closing the tab, then restore the agent without copying the old model.
pub(super) fn new_session(ui: &Tui, close: bool, folder: Option<String>) -> Option<String> {
    let agent = ui.local.agent();
    let mut launch = ui.data.read(|state| state.default_location().clone());
    launch.workspace_id = None;
    let current = match &*ui.route() {
        Route::Session { id } => ui
            .data
            .read(|s| s.session(id).map(|info| (&info.location).into()))
            .or_else(|| location::current(ui)),
        _ => None,
    };
    let mut at = current
        .filter(|here| {
            ui.config().new_location == opencode_local::cli_config::NewLocation::Inherit
                && Some(here) != location::error(ui).as_ref()
        })
        .unwrap_or(launch);
    // Use the already resolved Home directory before the first catalog
    // request. Otherwise the two lists can arrive under a different key
    // while the composer is still mounted at the launch placeholder.
    if at.directory == agstui_opencode_transport::UNREPORTED_FOLDER
        && let Some(folder) = folder
    {
        at.directory = folder;
    }
    if close {
        opencode_tui::tabs::close(ui, None);
    }
    location::navigate_home(ui, Some(at));
    ui.dialogs.clear();
    agent.map(|agent| agent.id.0)
}

// A plugin command binding adds an untitled command of the same name.
// Keep the host declaration visible above that layer, then pass execution
// straight through to the plugin guard and its original fallback.
pub(super) fn expose_guarded_commands(ui: &Tui) {
    use opentui::keymap::Layer;
    use std::rc::Rc;
    let window = ui.weak();
    let mut installed = None;
    ui.app.on_layout_changed(move |_, _, _| {
        let Some(ui) = window.upgrade() else {
            return;
        };
        let route = ui.route();
        if installed
            .as_ref()
            .is_some_and(|(current, _)| Rc::ptr_eq(current, &route))
        {
            return;
        }
        drop(installed.take());
        let mut layer = Layer::new().priority(2);
        for name in [
            "model.list",
            "agent.list",
            "agent.cycle",
            "agent.cycle.reverse",
            "variant.list",
            "variant.cycle",
            "prompt.skills",
            "session.undo",
            "session.interrupt",
        ] {
            let command = replace(&ui, Command::new(name, |_| false));
            if command.data.is_some() {
                layer = layer.command(command);
            }
        }
        installed = Some((route, ui.keymap.keymap().register_layer(layer)));
    });
}
