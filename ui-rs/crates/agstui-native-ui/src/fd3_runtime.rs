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
    let transport = Arc::new(
        SwitchboardTransport::new(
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
        .with_workspace_filter(options.workspace.map(|id| id.to_string()))
        .with_launch_machine(
            options.session.map(|id| id.to_string()),
            options.machine.map(|id| id.to_string()),
        ),
    );
    let resume = ResumeReport::new(
        transport.clone(),
        launch_cwd,
        options.workspace.map(|id| id.to_string()),
    );
    let mut driver = Box::pin(driver);
    // Poll the relay and startup on the same task. A lost relay cannot race a
    // failed list response into Host::attach. A gateway error remains refreshable.
    let route = runtime.block_on(async {
        tokio::select! {
            biased;
            _ = &mut driver => Err(StartupError::Relay),
            route = initial_route(&transport, options) => Ok(route),
        }
    })?;
    let guard = ShutdownGuard::monitor(&runtime, transport.clone(), driver);
    let result = shell_assembly::run_shell(&app, transport, clock, route, resume, &guard, mounted);
    guard.stop(&runtime)?;
    result
}

async fn initial_route(transport: &SwitchboardTransport, options: CliOptions) -> Route {
    if transport.refresh_sessions().await
        && let Some(id) = options.session.map(|id| id.to_string())
        && transport
            .open_session_with_navigation(&id, transport.begin_focus_navigation(&id))
            .await
    {
        return Route::Session { id: id.into() };
    }
    Route::Home
}
