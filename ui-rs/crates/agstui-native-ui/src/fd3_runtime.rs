use crate::{
    CliOptions, StartupError, resume_report::ResumeReport, shell_assembly,
    shutdown_guard::ShutdownGuard,
};
use agentstudio_link_core::LinkClock;
use agstui_opencode_transport::{
    Fd3GatewayBackend, Fd3HttpClient, Fd3MuxClient, SwitchboardTransport,
};
use opencode_tui::{Route, Tui};
use opentui::app::App;
use std::{os::unix::net::UnixStream, rc::Rc, sync::Arc};
use uuid::Uuid;

/// The caller owns terminal selection. The mounted hook runs on the UI thread
/// after the gateway readiness exchange, before the first terminal frame.
/// `launch_cwd` is where the launcher started, reported for OSC 7577 resume.
pub fn run_with_stream(
    app: App,
    stream: UnixStream,
    options: CliOptions,
    clock: Arc<dyn LinkClock>,
    launch_cwd: Option<String>,
    mounted: impl FnOnce(&Rc<Tui>),
) -> Result<(), StartupError> {
    run_with_query(app, stream, options, None, clock, launch_cwd, mounted)
}

pub fn run_with_query(
    app: App,
    stream: UnixStream,
    options: CliOptions,
    query: Option<String>,
    clock: Arc<dyn LinkClock>,
    launch_cwd: Option<String>,
    mounted: impl FnOnce(&Rc<Tui>),
) -> Result<(), StartupError> {
    let runtime = app.runtime();
    stream
        .set_nonblocking(true)
        .map_err(|_| StartupError::Relay)?;
    let socket = {
        let _entered = runtime.enter();
        tokio::net::UnixStream::from_std(stream).map_err(|_| StartupError::Relay)?
    };
    let (mux, driver) = Fd3MuxClient::new(socket);
    let backend = Fd3GatewayBackend::new(Arc::new(Fd3HttpClient::new(mux)));
    let mut transport = SwitchboardTransport::new(
        Arc::new(backend),
        clock.clone(),
        Arc::new(|| Uuid::now_v7().to_string()),
        Default::default(),
    )
    .map_err(|_| StartupError::Shell)?
    // The Router's existing R60 stage manifest requires the SHA-256 of
    // the encoded text, just as it does for a staged text prompt.
    .with_attachment_digest(opencode_util::hash::sha256_hex)
    .with_launch_directory(launch_cwd.clone())
    .with_workspace_filter(options.workspace.map(|id| id.to_string()));
    let mut driver = Box::pin(driver);
    // Poll the relay and startup on the same task. A lost relay cannot race a
    // failed list response into Host::attach. A gateway error remains refreshable.
    let route = runtime.block_on(async {
        tokio::select! {
            biased;
            _ = &mut driver => Err(StartupError::Relay),
            route = initial_route(&mut transport, &options,query) => Ok(route),
        }
    })?;
    let transport = Arc::new(transport);
    if options.session.is_none() && transport.directory_partial() {
        let directory = transport.clone();
        app.spawn(
            async move {
                directory.finish_initial_directory().await;
            },
            |_, ()| {},
        );
    }
    let resume = ResumeReport::new(
        transport.clone(),
        launch_cwd,
        options.workspace.map(|id| id.to_string()),
    );
    let guard = ShutdownGuard::monitor(&runtime, transport.clone(), driver);
    let result = shell_assembly::run_shell(&app, transport, clock, route, resume, &guard, mounted);
    guard.stop(&runtime)?;
    result
}

pub(crate) enum InitialView {
    Route(Route),
    Choose(String),
    Missing,
}
impl From<Route> for InitialView {
    fn from(route: Route) -> Self {
        Self::Route(route)
    }
}

async fn initial_route(
    transport: &mut SwitchboardTransport,
    options: &CliOptions,
    query: Option<String>,
) -> InitialView {
    let machine = options.machine.map(|id| id.to_string());
    let mut id = options.session.map(|id| id.to_string());
    transport.set_launch_machine(id.clone(), machine.clone());
    if !transport.refresh_sessions().await {
        return Route::Home.into();
    }
    if (id
        .as_ref()
        .is_some_and(|session| transport.session_machine(session).is_none())
        || query.is_some())
        && transport.directory_partial()
    {
        transport.finish_initial_directory().await;
        if let Some(id) = &id
            && transport.directory_partial()
            && transport.session_machine(id).is_none()
        {
            return InitialView::Choose(id.clone());
        }
    }
    if let Some(query) = query {
        let selection = transport.read_chat(|core, _, _, _, _, _| {
            use agstui_driving_core::SessionListViewState;
            let SessionListViewState::Loaded {
                sessions, partial, ..
            } = core.session_list()
            else {
                return Err(InitialView::Choose(query.clone()));
            };
            let needle = query.to_lowercase();
            let mut found = sessions.iter().filter(|row| {
                machine.as_ref().is_none_or(|m| m == &row.machine_id)
                    && (row.session_id.to_lowercase().starts_with(&needle)
                        || crate::session_picker_rows::clean(&row.title)
                            .to_lowercase()
                            .contains(&needle))
            });
            match (found.next(), found.next()) {
                (Some(row), None) if !partial => Ok(row.session_id.clone()),
                (None, _) if !partial => Err(InitialView::Missing),
                _ => Err(InitialView::Choose(query.clone())),
            }
        });
        match selection {
            Ok(found) => id = Some(found),
            Err(view) => return view,
        }
        transport.set_launch_machine(id.clone(), machine);
    }
    if let Some(id) = id
        && transport
            .open_session_with_navigation(&id, transport.begin_focus_navigation(&id))
            .await
    {
        return Route::Session { id: id.into() }.into();
    }
    Route::Home.into()
}
