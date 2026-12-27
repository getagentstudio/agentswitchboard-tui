use crate::{
    StartupError, desktop_actions, resume_report::ResumeReport, shutdown_guard::ShutdownGuard,
};
use adapter_api::client::Client;
use agentstudio_link_core::LinkClock;
use agstui_opencode_transport::{
    RefusingClientMcpConnector, RefusingPtyConnector, SwitchboardTransport, UNREPORTED_FOLDER,
};
use agstui_switchboard_plugin::{PLUGIN_ID, plugin, with_bound_state};
use opencode_local::cli_config::{Info, Resolved, Session, Verbosity, Visibility};
use opencode_tui::{Args, Deps, Route, Tui, routes::session::form::FORM_MODE};
use opentui::{
    app::App,
    keymap::{Binding, Condition, Disposer, Layer},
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
    // OSC 7501 reports an unread result as `done` or `error` only under this experiment.
    let info = Info {
        keybinds: Some(opencode_local::cli_config::Keybinds(
            [("model.dialog.provider".to_owned(), false.into())]
                .into_iter()
                .collect(),
        )),
        plugins: Some(vec![
            opencode_local::cli_config::Plugin::Name("-opencode.home.footer".to_owned()),
            opencode_local::cli_config::Plugin::Name("-opencode.btw".to_owned()),
        ]),
        // OpenCode's own default folds commands, diffs and plans into a count of tools.
        session: Some(Session {
            verbosity: Some(Verbosity::Medium),
            // A thought keeps its text on screen, as every other part does.
            thinking: Some(Visibility::Show),
            ..Default::default()
        }),
        experimental: Some([(TERMINAL_RESULTS.to_owned(), true)].into_iter().collect()),
        ..Default::default()
    };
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
        builtins: vec![opencode_plugin::Builtin::from(plugin())],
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
    tui.client_mcp
        .set_connector(Arc::new(RefusingClientMcpConnector));
    tui.terminals.set_connector(Arc::new(RefusingPtyConnector));
    app.defer(|_| opencode_plugin::contain::filter_panics());
    Ok(tui)
}

// A plugin's global key layer is limited to base mode. The inline question
// can own input for as long as it waits, so the keys that leave it are bound there too.
fn bind_form_navigation(tui: &Tui) -> Disposer {
    let weak = tui.weak();
    tui.keymap.keymap().register_layer(
        Layer::new()
            .enabled(Condition::when(move || {
                weak.upgrade()
                    .is_some_and(|tui| !tui.dialogs.is_open() && tui.keymap.mode() == FORM_MODE)
            }))
            .binding(Binding::new("f6").cmd("switchboard.sessions"))
            .binding(Binding::new("f7").cmd("switchboard.approvals"))
            .binding(Binding::new("ctrl+f").cmd("switchboard.search")),
    )
}

// Argument-taking completions normally append a space. Submit the exact bare
// command through OpenCode's normal slash parser on that first Enter instead.
fn bind_bare_side_chat(tui: &Tui) -> Disposer {
    let weak = tui.weak();
    let submit = weak.clone();
    tui.keymap.keymap().register_layer(
        Layer::new()
            .priority(1)
            .enabled(Condition::when(move || {
                weak.upgrade().is_some_and(|tui| {
                    !tui.dialogs.is_open()
                        && matches!(&*tui.route(), Route::Session { .. })
                        && tui.keymap.mode() == "autocomplete"
                        && tui.textarea.borrow().as_ref().is_some_and(|field| {
                            tui.app.focused().is_some_and(|focus| focus.is(field))
                                && field.text() == "/btw"
                        })
                })
            }))
            .binding(Binding::new("enter").run(move |_| {
                if let Some(tui) = submit.upgrade() {
                    tui.keymap.dispatch("prompt.autocomplete.hide", None);
                    tui.keymap.dispatch("prompt.submit", None);
                }
            })),
    )
}

// The inline editor consumes Ctrl+C as clear or dismiss. The first press
// remains its own. Catch a second consecutive press before form key routing.
fn install_form_exit(app: &App) -> Rc<std::cell::OnceCell<std::rc::Weak<Tui>>> {
    let owner = Rc::new(std::cell::OnceCell::<std::rc::Weak<Tui>>::new());
    let window = owner.clone();
    let mut previous = None;
    app.on_key_capture(move |cx, key| {
        if key.kind != opentui::input::KeyEventKind::Press {
            return;
        }
        let Some(tui) = window.get().and_then(std::rc::Weak::upgrade) else {
            return;
        };
        if !key.matches("ctrl+c") || tui.dialogs.is_open() || tui.keymap.mode() != FORM_MODE {
            previous = None;
            return;
        }
        let route = tui.route();
        if previous
            .replace(route.clone())
            .is_some_and(|last| Rc::ptr_eq(&last, &route))
        {
            cx.prevent_default();
            cx.stop_propagation();
            // The same terminal cleanup as the host's app.exit command.
            opencode_tui::features::title::clear(&tui);
            opencode_tui::features::attention::program_status::clear(&tui);
            opencode_tui::features::program_resume::clear(&tui);
            cx.quit();
        }
    });
    owner
}

/// Replacing the location slot would also remove the session interrupt hint.
pub(super) fn home_location(tui: &Tui, transport: &SwitchboardTransport) {
    if !matches!(&*tui.route(), Route::Home) || !transport.home_is_current() {
        return;
    }
    let mut location = opencode_tui::features::location::active(tui);
    let directory = transport.start_folder().unwrap_or_default();
    if directory.is_empty() {
        if !location.directory.is_empty() {
            location.directory.clear();
            opencode_tui::features::location::navigate_home(tui, Some(location));
        }
        return;
    }
    if location.directory != directory {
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
                    && Rc::ptr_eq(&route, &tui.route())
                    && next.home_is_current()
                    && next.start_folder().as_ref() == Some(&location.directory)
                {
                    opencode_tui::features::location::navigate_home(&tui, Some(location));
                }
            },
        );
    }
}

pub(crate) fn run_shell(
    app: &App,
    transport: Arc<SwitchboardTransport>,
    clock: Arc<dyn LinkClock>,
    route: Route,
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
    route: Route,
    resume: ResumeReport,
    adapter: Arc<dyn adapter_api::transport::Transport>,
    mounted: impl FnOnce(&Rc<Tui>),
) -> Result<(), StartupError> {
    transport.set_columns(app.size().0);
    let resized = transport.clone();
    app.on_resize(move |_, width, _| resized.set_columns(width));
    let handle = desktop_actions::bind(app, transport.clone());
    let resume = Rc::new(resume);
    with_bound_state(handle.clone(), || {
        let home = route == Route::Home;
        let upload_editor = crate::attachment_editor::install(app, transport.clone());
        let form_exit = install_form_exit(app);
        let tui = mount_with_transport(app, adapter, route)?;
        let _ = upload_editor.set(tui.weak());
        let _ = form_exit.set(tui.weak());
        if home {
            home_location(&tui, &transport);
        }
        // Before the terminal starts: OpenTUI sends the kept report once it has the terminal.
        resume.sync(app, &tui.route());
        let owner = tui.weak();
        let ids = transport.clone();
        let _copy = tui.keymap.keymap().register_layer(
            Layer::new().priority(2).command(
                opentui::keymap::Command::new("session.copy.id", move |_| {
                    if let Some(tui) = owner.upgrade()
                        && let Route::Session { id } = &*tui.route()
                        && let Some(real) = ids.real_id(id.as_str())
                    {
                        tui.app.copy_to_clipboard(&real);
                        tui.dialogs.clear();
                    }
                })
                .title("Copy session ID"),
            ),
        );
        let window = tui.weak();
        let start = transport.clone();
        let _choose_before_submit = tui.keymap.keymap().register_layer(
            Layer::new()
                .priority(2)
                .enabled(Condition::when(move || {
                    window.upgrade().is_some_and(|ui| {
                        matches!(&*ui.route(), Route::Home)
                            && !ui.dialogs.is_open()
                            && ui.keymap.mode() == "base"
                            && ui.textarea.borrow().as_ref().is_some_and(|area| {
                                ui.app.focused().is_some_and(|focus| focus.is(area))
                                    && !area.text().trim().is_empty()
                                    && area.text() != "/folder"
                            })
                            && start.needs_workspace()
                    })
                }))
                .binding(Binding::new("enter").cmd("switchboard.start.choose")),
        );
        let window = tui.weak();
        let retry = window.clone();
        let unavailable = transport.clone();
        let _explain_missing_catalog = tui.keymap.keymap().register_layer(
            Layer::new()
                .priority(3)
                .enabled(Condition::when(move || {
                    window.upgrade().is_some_and(|ui| {
                        !ui.dialogs.is_open()
                            && ui.keymap.mode() == "base"
                            && ui.textarea.borrow().as_ref().is_some_and(|area| {
                                ui.app.focused().is_some_and(|focus| focus.is(area))
                                    && !area.text().trim().is_empty()
                                    && area.text() != "/folder"
                            })
                            && (!ui.local.catalog_ready() || ui.local.agent().is_none())
                    })
                }))
                .binding(Binding::new("enter").run(move |_| {
                    if let Some(tui) = retry.upgrade() {
                        tui.toasts.error(
                            unavailable
                                .catalog_notice()
                                .unwrap_or_else(|| agstui_opencode_transport::READ_FAILED.into()),
                        );
                        unavailable.retry_home_catalog();
                    }
                })),
        );
        let _form_navigation = bind_form_navigation(&tui);
        let _bare_side_chat = bind_bare_side_chat(&tui);
        let _home_submit = crate::home_submit::install(&tui, transport.clone());
        let _home_pickers = crate::catalog_loading::home_pickers(&tui, transport.clone());
        let _effort = crate::selection_recovery::keep_effort(&tui, transport.clone());
        let _route = desktop_actions::watch_session_route(
            &tui,
            transport.clone(),
            handle.clone(),
            resume.clone(),
        );
        if !home {
            crate::catalog_loading::load(&tui, transport.clone());
        }
        desktop_actions::install(&tui, transport, clock, handle, resume);
        if home {
            let weak = tui.weak();
            app.defer(move |_| {
                if let Some(tui) = weak.upgrade() {
                    let _ = tui.keymap.dispatch("switchboard.sessions", None);
                }
            });
        }
        mounted(&tui);
        let result = app.clone().run().map_err(|_| StartupError::TerminalSetup);
        tui.plugins.deactivate_all();
        result
    })
}

#[cfg(test)]
#[path = "shell_assembly_test.rs"]
mod tests;
