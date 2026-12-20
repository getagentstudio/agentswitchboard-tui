use crate::system_link_clock::SystemLinkClock;
use crate::{CliOptions, StartupError, shell_assembly, shutdown_guard::ShutdownGuard};
use agentstudio_link_core::LinkClock;
use agstui_opencode_transport::{
    Fd3GatewayBackend, Fd3HttpClient, Fd3MuxClient, SwitchboardTransport,
};
use opencode_tui::{Route, Tui};
use opentui::app::App;
use std::{os::unix::net::UnixStream, rc::Rc, sync::Arc};
use uuid::Uuid;

pub fn run_native_ui(options: CliOptions) -> Result<(), StartupError> {
    let stream = local_peer_auth::adopt_fd3_socket().map_err(|_| StartupError::Relay)?;
    let app = App::new(opencode_tui::app::options()).map_err(|_| StartupError::TerminalSetup)?;
    run_with_stream(
        app,
        stream,
        options,
        Arc::new(SystemLinkClock::starting_now()),
        |_| {},
    )
}

/// The caller owns terminal selection. The mounted hook runs on the UI thread
/// after the gateway readiness exchange, before the first terminal frame.
pub fn run_with_stream(
    app: App,
    stream: UnixStream,
    options: CliOptions,
    clock: Arc<dyn LinkClock>,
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
        .with_workspace_filter(options.workspace.map(|id| id.to_string())),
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
    let guard = ShutdownGuard::monitor(&runtime, app.proxy(), driver);
    let result = shell_assembly::run_shell(&app, transport, clock, route, &guard, mounted);
    guard.stop(&runtime)?;
    result
}

async fn initial_route(transport: &SwitchboardTransport, options: CliOptions) -> Route {
    if transport.refresh_sessions().await
        && let Some(id) = options.session.map(|id| id.to_string())
        && transport.open_session(&id).await
    {
        return Route::Session { id: id.into() };
    }
    Route::Home
}
