//! Reuse the host declaration (including dynamic palette conditions and slash
//! aliases). The original bindings keep dispatching by the same command ID.
use opencode_tui::{Route, Tui, features::location};
use opentui::keymap::{Command, CommandQuery, Visibility};

// OpenCode allocates a new route even when it remounts the same editor.
pub(super) fn at_place(ui: &Tui, origin: &Route) -> bool {
    ui.route().as_ref() == origin
}

pub(super) fn dispatch(ui: &Tui, name: &str) {
    if ui.keymap.dispatch(name, None) != opentui::keymap::RunResult::Ok {
        crate::toast_notices::show_error(ui, "That command isn't available here.");
    }
}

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

// Resolve collisions before OpenCode removes plugin aliases in unshadow().
// Keep the host ID for its own key bindings, but expose just the local picker.
fn navigation(ui: &Tui) -> opentui::keymap::Disposer {
    use opencode_tui_ui::keymap::TuiCommand;
    use opentui::keymap::Layer;
    let map = ui.keymap.keymap();
    let registered = map.commands(&CommandQuery::visibility(Visibility::Registered));
    let mut layer = Layer::new().priority(5);
    for entry in &registered {
        let Some(local) = entry.data_as::<TuiCommand>() else {
            continue;
        };
        let Some(word) = local
            .slash
            .as_ref()
            .filter(|_| entry.name.starts_with("switchboard."))
        else {
            continue;
        };
        for host in &registered {
            let Some(other) = host.data_as::<TuiCommand>().and_then(|c| c.slash.as_ref()) else {
                continue;
            };
            if host.name.starts_with("switchboard.")
                || !std::iter::once(&word.name)
                    .chain(&word.aliases)
                    .any(|s| s == &other.name || other.aliases.contains(s))
            {
                continue;
            }
            let window = ui.weak();
            let id = entry.name.clone();
            let Some(mut displaced) = host.data_as::<TuiCommand>().cloned() else {
                continue;
            };
            displaced.slash = None;
            displaced.palette = opentui::keymap::Condition::Never;
            layer = layer.command(
                Command::new(host.name.clone(), move |_| {
                    if let Some(ui) = window.upgrade() {
                        dispatch(&ui, &id);
                    }
                })
                .data(displaced),
            );
        }
    }
    map.register_layer(layer)
}

// OpenCode's clear::new_location is private. Resolve its location before
// closing the tab, then restore the agent without copying the old model.
pub(super) fn new_session(
    ui: &Tui,
    close: bool,
    home: &agstui_opencode_transport::SwitchboardTransport,
) -> Option<String> {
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
        && let Some(folder) = home.start_folder()
    {
        at.directory = folder;
    }
    if close {
        opencode_tui::tabs::close(ui, None);
    }
    location::navigate_home(ui, Some(home.record_home(at)));
    ui.dialogs.clear();
    agent?.model.map(|model| model.provider_id.0)
}

fn mode_alias(ui: &Tui) -> opentui::keymap::Disposer {
    exact_slash_alias(ui, "agent.list", "mode")
}

fn model_alias(ui: &Tui) -> opentui::keymap::Disposer {
    exact_slash_alias(ui, "model.list", "model")
}

fn exact_slash_alias(
    ui: &Tui,
    command_id: &'static str,
    word: &'static str,
) -> opentui::keymap::Disposer {
    use opencode_tui_ui::keymap::TuiCommand;
    use opentui::keymap::{Condition, Layer};
    let window = ui.weak();
    let token = format!("/{word}");
    // Keep /mo ranked as /models. Only the exact word adds a visible alias.
    let mut layer = Layer::new().priority(5).enabled(Condition::when(move || {
        window.upgrade().is_some_and(|ui| {
            ui.textarea.borrow().as_ref().is_some_and(|area| {
                area.text().split(char::is_whitespace).next() == Some(token.as_str())
            })
        })
    }));
    // Only add metadata. Dispatch still runs the original command and its guards.
    let command = replace(ui, Command::new(command_id, |_| false));
    if let Some(mut data) = command.data_as::<TuiCommand>().cloned()
        && let Some(slash) = data.slash.as_mut()
        && !slash.aliases.iter().any(|alias| alias == word)
    {
        slash.aliases.push(word.into());
        layer = layer.command(command.data(data));
    }
    ui.keymap.keymap().register_layer(layer)
}

// A plugin command binding adds an untitled command of the same name.
// Keep the host declaration visible above that layer, then pass execution
// straight through to the plugin guard and its original fallback.
pub(super) fn expose_guarded_commands(
    ui: &Tui,
    source: std::sync::Arc<agstui_opencode_transport::SwitchboardTransport>,
) {
    use opentui::keymap::Layer;
    use std::rc::Rc;
    let window = ui.weak();
    crate::account_switch_dialog::install(ui, source.clone());
    let mut installed = None;
    let mut initial = Some([
        mode_alias(ui),
        model_alias(ui),
        navigation(ui),
        ui.keymap
            .keymap()
            .register_layer(crate::command_access::restrict(
                ui,
                &source,
                Layer::new().priority(8),
            )),
    ]);
    source.set_local_commands(crate::command_access::local_words(ui));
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
        // The session view mounts its own commands lazily after Home.
        drop(initial.take());
        let modes = mode_alias(&ui);
        let models = model_alias(&ui);
        let navigation_layer = navigation(&ui);
        let mut layer = Layer::new()
            .priority(2)
            .command(project_menu(&ui, source.clone()));
        if matches!(&*route, Route::Session { .. }) {
            // The plugin host defers set_enabled. The first loss frame can
            // already offer the tap when the user opens the palette.
            let window = ui.weak();
            let mut reconnect = replace(
                &ui,
                Command::new("switchboard.reconnect", move |_| {
                    if let Some(ui) = window.upgrade() {
                        dispatch(&ui, "switchboard.reconnect.tap");
                    }
                }),
            );
            if reconnect.data.is_some() {
                let current = ui.weak();
                reconnect.enabled = opentui::keymap::Condition::when(move || {
                    current.upgrade().is_some_and(|ui| {
                        matches!(&*ui.route(), Route::Session{id} if
                            agstui_switchboard_plugin::PluginHandle::for_window()
                            .is_some_and(|handle| handle.state().reconnect_available(id.as_str())))
                    })
                });
                layer = layer.command(reconnect);
            }
            let window = ui.weak();
            layer = layer.command(replace(
                &ui,
                Command::new("session.fork", move |_| {
                    if let Some(ui) = window.upgrade() {
                        fork_dialog::show(&ui);
                    }
                }),
            ));
        }
        for name in [
            "model.list",
            "agent.list",
            "agent.cycle",
            "agent.cycle.reverse",
            "variant.list",
            "variant.cycle",
            "prompt.skills",
            "session.interrupt",
        ] {
            let command = replace(&ui, Command::new(name, |_| false));
            if command.data.is_some() {
                layer = layer.command(command);
            }
        }
        let map = ui.keymap.keymap();
        let admission = crate::command_access::restrict(&ui, &source, Layer::new().priority(8));
        source.set_local_commands(crate::command_access::local_words(&ui));
        installed = Some((
            route,
            [
                modes,
                models,
                navigation_layer,
                map.register_layer(layer),
                map.register_layer(admission),
            ],
        ));
    });
}

#[path = "fork_dialog.rs"]
mod fork_dialog;

// The store reads projects on connection and has no project-only invalidation.
// Refresh through the public client before exposing the cached rows.
fn project_menu(
    ui: &Tui,
    source: std::sync::Arc<agstui_opencode_transport::SwitchboardTransport>,
) -> Command<u32> {
    let owner = ui.weak();
    replace(
        ui,
        Command::new("open.menu", move |_| {
            let Some(ui) = owner.upgrade() else {
                return;
            };
            let route = ui.route();
            let weak = ui.weak();
            let source = source.clone();
            let client = ui.data.client().clone();
            let initial = ui.data.project_sync();
            ui.app.spawn(
                async move {
                    let _ = initial.await;
                    client.project_list(&Default::default()).await
                },
                move |_, result| {
                    let Some(ui) = weak.upgrade() else {
                        return;
                    };
                    if !at_place(&ui, &route) || ui.dialogs.is_open() {
                        return;
                    }
                    match result
                        .map_err(|_| "Could not read projects. Check the Mac and workspace.")
                        .and_then(|rows| source.publish_projects(&ui.data, rows))
                    {
                        Ok(truncated) => {
                            crate::toast_notices::dismiss(&ui);
                            opencode_tui::dialogs::open::show(&ui);
                            if truncated {
                                crate::toast_notices::show_warning(
                                    &ui,
                                    "Only some folders are listed.",
                                );
                            }
                        }
                        Err(reason) => crate::toast_notices::show_error(&ui, reason),
                    }
                },
            );
        }),
    )
}

// Preserve the original guards and pass through to the registered handler. The palette searches its
// description too, so a changing queue count need not become a command ID.
pub(super) fn searchable_labels(ui: &Tui, handle: agstui_switchboard_plugin::PluginHandle) {
    use opencode_tui_ui::keymap::TuiCommand;
    use opentui::keymap::Layer;
    let weak = ui.weak();
    let mut installed = None;
    ui.app.on_layout_changed(move |_, _, _| {
        let Some(ui) = weak.upgrade() else { return };
        let labels = handle.state().navigation_labels();
        if installed
            .as_ref()
            .is_some_and(|(previous, _)| previous == &labels)
        {
            return;
        }
        drop(installed.take());
        let mut layer = Layer::new();
        for (id, label) in &labels {
            let Some(label) = label else {
                continue;
            };
            let original = replace(&ui, Command::new(*id, |_| false));
            if let Some(mut data) = original.data_as::<TuiCommand>().cloned() {
                data.description = Some(label.clone());
                layer = layer.command(original.data(data));
            }
        }
        installed = Some((labels, ui.keymap.keymap().register_layer(layer)));
    });
}
