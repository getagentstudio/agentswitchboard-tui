use crate::{
    StartupError, desktop_actions, resume_report::ResumeReport, shutdown_guard::ShutdownGuard,
};
use adapter_api::client::Client;
use agentstudio_link_core::LinkClock;
use agstui_opencode_transport::{
    RefusingClientMcpConnector, RefusingPtyConnector, SwitchboardTransport, UNREPORTED_FOLDER,
};
use agstui_switchboard_plugin::{PLUGIN_ID, plugin, with_shell_controls};
use opencode_local::cli_config::Resolved;
use opencode_tui::{Args, Deps, Route, Tui, routes::session::form::FORM_MODE};
use opentui::{
    app::App,
    keymap::{Condition, Layer},
};
use std::{rc::Rc, sync::Arc};

const TERMINAL_RESULTS: &str = "terminal-results";

pub fn mount_switchboard_shell(
    app: &App,
    transport: Arc<SwitchboardTransport>,
    route: Route,
) -> Result<Rc<Tui>, StartupError> {
    mount_with_transport(app, transport, route)
}

fn mount_with_transport(
    app: &App,
    transport: Arc<dyn adapter_api::transport::Transport>,
    route: Route,
) -> Result<Rc<Tui>, StartupError> {
    let client = Client::with_transport("http://switchboard.invalid", transport)
        .map_err(|_| StartupError::Shell)?;
    let (info, warning) =
        crate::agstui_config::load(crate::agstui_config::config_path(if app.is_headless() {
            None
        } else {
            crate::cli_arguments::launch_home()
        }));
    let config = Resolved::new(info, |_| None);
    if config.info.experiment("client-mcp")
        || opencode_tui::media::rich_media(&config.info, "test", None)
        || !config.info.experiment(TERMINAL_RESULTS)
    {
        return Err(StartupError::Shell);
    }
    let deps = Deps {
        client,
        directory: UNREPORTED_FOLDER.into(),
        config,
        roots: None,
        route,
        continue_: false,
        events: true,
        builtins: vec![
            opencode_plugin::Builtin::from(plugin()),
            opencode_plugin::Builtin::from(agstui_switchboard_plugin::empty_directory_plugin()),
        ],
    };
    let tui = opencode_tui::app::mount_with(
        app,
        deps,
        Args {
            no_plugins: true,
            flags: Some("-rich_media".into()),
            ..Default::default()
        },
    );
    if tui.client_mcp.connected()
        || tui.rich_media()
        || tui
            .plugins
            .entries()
            .iter()
            .any(|e| e.id == "opencode.btw" && e.status == opencode_plugin::Status::Active)
        || !tui
            .plugins
            .entries()
            .iter()
            .any(|e| e.id == PLUGIN_ID && e.status == opencode_plugin::Status::Active)
    {
        tui.plugins.deactivate_all();
        return Err(StartupError::Shell);
    }
    set_directory_hidden(&tui, matches!(&*tui.route(), Route::Home));
    tui.client_mcp
        .set_connector(Arc::new(RefusingClientMcpConnector));
    tui.terminals.set_connector(Arc::new(RefusingPtyConnector));
    app.defer(|_| opencode_plugin::contain::filter_panics());
    if let Some(message) = warning {
        use opencode_tui_ui::toast::{ToastOptions, Variant};
        tui.toasts
            .show(ToastOptions::new(Variant::Warning, message));
    }
    Ok(tui)
}

fn active_question(tui: &Tui) -> Option<(String, adapter_api::generated::FormID)> {
    if tui.dialogs.is_open() || tui.keymap.mode() != FORM_MODE {
        return None;
    }
    let route = tui.route();
    let Route::Session { id } = &*route else {
        return None;
    };
    tui.data.read(|state| {
        opencode_tui::subagents::subtree(state, id)
            .iter()
            .find_map(|owner| state.forms(owner.as_str(), None).first().copied())
            .map(|form| (form.info.session_id.clone(), form.info.id.clone()))
    })
}

fn install_form_keys(
    app: &App,
    clock: Arc<dyn LinkClock>,
) -> Rc<std::cell::OnceCell<std::rc::Weak<Tui>>> {
    use opentui::widget::Widget;
    let owner = Rc::new(std::cell::OnceCell::<std::rc::Weak<Tui>>::new());
    // A store notification can precede paint, or arrive behind a dialog.
    // Observe the painted frame without changing its cells.
    let painted = Rc::new(std::cell::RefCell::new(None));
    let visible = painted.clone();
    let window = owner.clone();
    let timer = clock.clone();
    app.root().add_filter(opentui::post::from_fn(move |_, _| {
        let current = window
            .get()
            .and_then(std::rc::Weak::upgrade)
            .and_then(|ui| active_question(&ui));
        let mut seen = visible.borrow_mut();
        if seen.as_ref().map(|(id, _)| id) != current.as_ref() {
            *seen =
                current.map(|id| (id, timer.now().after(std::time::Duration::from_millis(700))));
        }
    }));
    let window = owner.clone();
    let mut previous = None;
    app.on_key_capture(move |cx, key| {
        if key.kind == opentui::input::KeyEventKind::Release {
            return;
        }
        let Some(tui) = window.get().and_then(std::rc::Weak::upgrade) else {
            return;
        };
        if tui.dialogs.is_open() || tui.keymap.mode() != FORM_MODE {
            previous = None;
            return;
        }
        let exit = key.matches("ctrl+c");
        if !exit {
            previous = None;
        }
        // The host binds the palette in base mode only. Open it synchronously
        // so the rest of this input burst belongs to the palette.
        if key.matches("ctrl+p") {
            cx.prevent_default();
            cx.stop_propagation();
            tui.keymap.dispatch("command.palette.show", None);
            return;
        }
        if exit
            && key.kind == opentui::input::KeyEventKind::Press
            && previous
                .replace(tui.route())
                .is_some_and(|last| crate::host_commands::at_place(&tui, &last))
        {
            cx.prevent_default();
            cx.stop_propagation();
            // The same terminal cleanup as the host's app.exit command.
            opencode_tui::features::title::clear(&tui);
            opencode_tui::features::attention::program_status::clear(&tui);
            opencode_tui::features::program_resume::clear(&tui);
            cx.quit();
            return;
        }
        let question = active_question(&tui);
        let seen = painted.borrow();
        let deadline = seen
            .as_ref()
            .filter(|(id, _)| Some(id) == question.as_ref())
            .map(|(_, at)| *at);
        use opentui::input::KeyCode;
        // Choice rows blur the editor. In a focused text field, digits
        // and spaces are ordinary input.
        let decision = exit
            || matches!(
                key.code,
                KeyCode::Enter | KeyCode::Escape | KeyCode::Tab | KeyCode::BackTab
            )
            || (tui.app.focused().is_none() && matches!(key.code, KeyCode::Char(' ' | '1'..='9')));
        if deadline.is_none_or(|at| decision && !clock.now().has_reached(at))
            && !key.matches("ctrl+x")
            && !tui.keymap.leader_active()
        {
            cx.prevent_default();
            cx.stop_propagation();
        }
    });
    owner
}

// OpenCode's Open::choose clears the project dialog and then navigates
// synchronously in the same deferred callback. Consume just that navigation.
// An Escape has no new route and later location refreshes are display only.
fn project_choice(tui: &Tui, source: Arc<SwitchboardTransport>) -> opentui::keymap::Disposer {
    let window = tui.weak();
    let opened = std::cell::Cell::new(false);
    tui.keymap.keymap().on_state(move || {
        let Some(ui) = window.upgrade() else { return };
        if ui.dialogs.key().as_deref() == Some(opencode_tui::dialogs::open::KEY) {
            opened.set(true);
        } else if !ui.dialogs.is_open() && opened.replace(false) {
            let before = ui.route();
            let owner = window.clone();
            let source = source.clone();
            ui.app.defer(move |_| {
                let Some(ui) = owner.upgrade() else { return };
                if matches!(*ui.route(), Route::Home) && !Rc::ptr_eq(&before, &ui.route()) {
                    let target = opencode_tui::features::location::home_target(&ui);
                    if let Err(reason) = source.choose_project(&target.directory) {
                        ui.toasts.error(reason);
                    }
                }
            });
        }
    })
}

fn set_directory_hidden(tui: &Rc<Tui>, hidden: bool) {
    let id = agstui_switchboard_plugin::empty_directory_plugin().id;
    if tui
        .plugins
        .entries()
        .iter()
        .any(|entry| entry.id == id && (entry.status == opencode_plugin::Status::Active) != hidden)
    {
        let host: Rc<dyn opencode_plugin::Host> = tui.clone();
        tui.plugins.set_active(&host, id, hidden);
    }
}

pub(super) fn sync_directory_slot(tui: &Rc<Tui>, home: &SwitchboardTransport) {
    set_directory_hidden(
        tui,
        matches!(&*tui.route(), Route::Home) && home.start_folder().is_none(),
    );
}

pub(super) fn refresh_home(tui: &Rc<Tui>, home: &SwitchboardTransport) {
    sync_directory_slot(tui, home);
    if !tui.dialogs.is_open() && home.start_folder().is_some() {
        home_location(tui, home);
    }
}

/// Replacing the location slot would also remove the session interrupt hint.
pub(super) fn home_location(tui: &Tui, transport: &SwitchboardTransport) {
    if !matches!(&*tui.route(), Route::Home) {
        return;
    }
    if !transport.home_is_current() {
        return;
    }
    let mut location = opencode_tui::features::location::active(tui);
    let directory = transport.start_folder().unwrap_or_default();
    if directory.is_empty() {
        if !location.directory.is_empty() {
            location.directory.clear();
            opencode_tui::features::location::navigate_home(
                tui,
                Some(transport.record_home(location)),
            );
        }
        return;
    }
    if location.directory != directory {
        let starting_location = location.clone();
        location.directory = directory;
        // Preserve the active Home catalog while loading a different folder.
        // An immediate Enter retry must still use the same operation.
        let reads = opencode_tui::prompt::metadata::sync(&tui.data, &location);
        let owner = tui.weak();
        let route = tui.route();
        let next = transport.clone();
        tui.app.spawn(
            async move {
                for read in reads {
                    let _ = read.await;
                }
            },
            move |_, ()| {
                if let Some(tui) = owner.upgrade()
                    && crate::host_commands::at_place(&tui, &route)
                    && opencode_tui::features::location::active(&tui) == starting_location
                    && next.home_is_current()
                    && next.start_folder().as_ref() == Some(&location.directory)
                {
                    opencode_tui::features::location::navigate_home(
                        &tui,
                        Some(next.record_home(location)),
                    );
                }
            },
        );
    }
}

pub(crate) fn run_shell(
    app: &App,
    transport: Arc<SwitchboardTransport>,
    clock: Arc<dyn LinkClock>,
    route: impl Into<crate::fd3_runtime::InitialView>,
    resume: ResumeReport,
    _guard: &ShutdownGuard,
    mounted: impl FnOnce(&Rc<Tui>),
) -> Result<(), StartupError> {
    run_with_adapter(
        app,
        transport.clone(),
        clock,
        route,
        resume,
        transport,
        mounted,
    )
}

fn run_with_adapter(
    app: &App,
    transport: Arc<SwitchboardTransport>,
    clock: Arc<dyn LinkClock>,
    route: impl Into<crate::fd3_runtime::InitialView>,
    resume: ResumeReport,
    adapter: Arc<dyn adapter_api::transport::Transport>,
    mounted: impl FnOnce(&Rc<Tui>),
) -> Result<(), StartupError> {
    let files = transport.clone();
    let awaiting_idle_sync = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let handle = desktop_actions::bind(
        app,
        transport.clone(),
        clock.clone(),
        awaiting_idle_sync.clone(),
    )
    .with_composer_paste(move |host, text| {
        crate::attachment_editor::paste_attachment(&files, host, text)
    });
    let resume = Rc::new(resume);
    let upload_editor = crate::attachment_editor::install(app, transport.clone(), handle.clone());
    let form_keys = install_form_keys(app, clock.clone());
    let window = form_keys.clone();
    with_shell_controls(
        handle.clone(),
        upload_editor.file_chips(),
        move || {
            window
                .get()
                .and_then(std::rc::Weak::upgrade)
                .is_some_and(|ui| ui.keymap.mode() == FORM_MODE)
        },
        || {
            use crate::fd3_runtime::InitialView;
            let (route, search) = match route.into() {
                InitialView::Route(route) => (route, Ok(String::new())),
                InitialView::Choose(query) => (Route::Home, Ok(query)),
                InitialView::Missing => (Route::Home, Err("No matching session found.")),
            };
            let home = route == Route::Home;
            let tui = mount_with_transport(app, adapter, route)?;
            crate::host_commands::expose_guarded_commands(&tui, transport.clone());
            let _upload_commands = upload_editor.bind(&tui, transport.clone());
            let _ = form_keys.set(tui.weak());
            if home {
                home_location(&tui, &transport);
            }
            // Before the terminal starts: OpenTUI sends the kept report once it has the terminal.
            resume.sync(app, &tui.route());
            let owner = tui.weak();
            let ids = transport.clone();
            let session = tui.weak();
            let copy = opentui::keymap::Command::new("session.copy.id", move |_| {
                let Some(tui) = owner.upgrade() else {
                    return false;
                };
                let Route::Session { id } = &*tui.route() else {
                    return false;
                };
                match ids.real_id(id.as_str()) {
                    Some(real) if real == id.as_str() => return false,
                    Some(real) if tui.app.copy_to_clipboard(&real) => {}
                    _ => tui.toasts.error("Failed to copy session ID"),
                }
                tui.dialogs.clear();
                true
            })
            .title("Copy session ID")
            .category("Session")
            .namespace("palette");
            let _copy = tui.keymap.keymap().register_layer(
                Layer::new()
                    .priority(2)
                    .enabled(Condition::when(move || {
                        session
                            .upgrade()
                            .is_some_and(|ui| matches!(&*ui.route(), Route::Session { .. }))
                    }))
                    .command(crate::host_commands::replace(&tui, copy)),
            );
            crate::host_commands::searchable_labels(&tui, handle.clone());
            let _stop_wait =
                crate::prompt_delivery::wait_for_stop(&tui, transport.clone(), handle.clone());
            let _mode_wait = crate::prompt_delivery::wait_for_mode(&tui, transport.clone());
            let _disabled = crate::prompt_delivery::block_disconnected(&tui, transport.clone());
            let unavailable = transport.clone();
            let _explain_missing_catalog = crate::prompt_delivery::bind(
                &tui,
                3,
                |ui| {
                    ui.textarea
                        .borrow()
                        .as_ref()
                        .is_some_and(|area| area.text() != "/projects")
                        && (!ui.local.catalog_ready()
                            || ui.local.agent().is_none()
                            || ui.local.selection().is_none())
                },
                move |ui, _| {
                    ui.toasts.error(
                        unavailable
                            .catalog_notice()
                            .unwrap_or_else(|| agstui_opencode_transport::READ_FAILED.into()),
                    );
                    unavailable.retry_home_catalog();
                    true
                },
            );
            let _reopen = crate::reopen_chat::bind(&tui, transport.clone());
            let _slash_commands = crate::slash_commands::bind(&tui, transport.clone());
            let _home_submit = crate::home_submit::install(&tui, transport.clone(), handle.clone());
            let _home_pickers =
                crate::catalog_loading::home_pickers(&tui, transport.clone(), handle.clone());
            let _effort = crate::selection_recovery::keep_effort(&tui, transport.clone());
            let _project = project_choice(&tui, transport.clone());
            let _route = desktop_actions::watch_session_route(
                &tui,
                transport.clone(),
                handle.clone(),
                resume.clone(),
            );
            if !home {
                crate::catalog_loading::load(&tui, transport.clone(), handle.clone());
            }
            let _tabs = crate::tab_indicators::install(&tui, transport.clone(), handle.clone());
            desktop_actions::install(
                &tui,
                transport,
                clock,
                handle,
                resume,
                search,
                awaiting_idle_sync,
            );
            mounted(&tui);
            let result = app.clone().run().map_err(|_| StartupError::TerminalSetup);
            tui.plugins.deactivate_all();
            result
        },
    )
}

#[cfg(test)]
#[path = "shell_assembly_test.rs"]
mod tests;
