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
    Choose {
        query: String,
        notice: Option<String>,
    },
}
impl From<Route> for InitialView {
    fn from(route: Route) -> Self {
        Self::Route(route)
    }
}

enum NameMatch {
    Unique(String),
    Multiple,
    StaleMatches,
    NoneConfirmed,
    Incomplete,
}

async fn refresh_for_launch(transport: &SwitchboardTransport) -> bool {
    if transport.directory_partial() {
        transport.finish_initial_directory().await
    } else {
        transport.catchup_sessions().await
    }
}

fn choose_notice(query: String, notice: String) -> InitialView {
    InitialView::Choose {
        query,
        notice: Some(notice),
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
    let mut initial_retried = false;
    if !transport.refresh_sessions().await {
        let recovered =
            (id.is_some() || query.is_some()) && transport.finish_initial_directory().await;
        if recovered {
            initial_retried = true;
        } else {
            let detail = transport
                .session_list_error()
                .unwrap_or_else(|| "could not reach the gateway".into());
            if let Some(id) = id {
                return choose_notice(
                    String::new(),
                    format!("Could not load sessions to open {id}: {detail}"),
                );
            }
            if let Some(query) = query {
                return choose_notice(
                    String::new(),
                    format!("Could not load sessions to find \"{query}\": {detail}"),
                );
            }
            return Route::Home.into();
        }
    }
    if let Some(query) = query {
        let refreshed = if initial_retried && !transport.directory_partial() {
            true
        } else {
            refresh_for_launch(transport).await
        };
        let selection = transport.read_chat(|core, _, _, _, _, _| {
            use agstui_driving_core::SessionListViewState;
            let SessionListViewState::Loaded {
                sessions, partial, ..
            } = core.session_list()
            else {
                return NameMatch::Incomplete;
            };
            let needle = query.to_lowercase();
            let mut found = sessions.iter().filter(|row| {
                machine.as_ref().is_none_or(|m| m == &row.machine_id)
                    && (row.session_id.to_lowercase().starts_with(&needle)
                        || crate::session_picker_rows::clean(&row.title)
                            .to_lowercase()
                            .contains(&needle))
            });
            match (found.next(), found.next(), !partial && refreshed) {
                (Some(row), None, true) => NameMatch::Unique(row.session_id.clone()),
                (Some(_), Some(_), true) => NameMatch::Multiple,
                (Some(_), _, false) => NameMatch::StaleMatches,
                (None, _, true) => NameMatch::NoneConfirmed,
                (None, _, false) => NameMatch::Incomplete,
            }
        });
        match selection {
            NameMatch::Unique(found) => id = Some(found),
            NameMatch::Multiple => {
                return InitialView::Choose {
                    query,
                    notice: None,
                };
            }
            NameMatch::StaleMatches => {
                let scope = transport.checked_machines_label(machine.as_deref());
                return choose_notice(
                    query.clone(),
                    format!(
                        "Could not finish loading sessions on {scope} to check for newer matches for \"{query}\". Showing cached matches."
                    ),
                );
            }
            NameMatch::NoneConfirmed => {
                let scope = transport.checked_machines_label(machine.as_deref());
                return choose_notice(
                    String::new(),
                    format!("No matching session found for \"{query}\" on {scope}."),
                );
            }
            NameMatch::Incomplete => {
                let scope = transport.checked_machines_label(machine.as_deref());
                return choose_notice(
                    String::new(),
                    format!(
                        "Could not finish loading sessions on {scope} to find \"{query}\". Choose from the list, or reopen Sessions to refresh."
                    ),
                );
            }
        }
        transport.set_launch_machine(id.clone(), machine.clone());
    } else if let Some(requested_id) = &id {
        use agstui_opencode_transport::LaunchLookup;
        let mut refreshed = true;
        if transport.lookup_launch_session(requested_id, machine.as_deref()) != LaunchLookup::Found
            && !(initial_retried && !transport.directory_partial())
        {
            refreshed = refresh_for_launch(transport).await;
        }
        match transport.lookup_launch_session(requested_id, machine.as_deref()) {
            LaunchLookup::Found => {}
            LaunchLookup::Ambiguous { machines } => {
                return choose_notice(
                    requested_id.clone(),
                    format!(
                        "Session {requested_id} exists on multiple Macs ({machines}). Choose from the list."
                    ),
                );
            }
            LaunchLookup::OnOtherMachine { requested, other } => {
                let notice = if !refreshed || transport.directory_partial() {
                    format!(
                        "Could not finish loading sessions on {requested} to find {requested_id}; it is on {other}. Choose from the list, or reopen Sessions to refresh."
                    )
                } else {
                    format!(
                        "Session {requested_id} was not found on {requested}; it is on {other}."
                    )
                };
                return choose_notice(String::new(), notice);
            }
            LaunchLookup::Missing { scope } => {
                let notice = if !refreshed || transport.directory_partial() {
                    format!(
                        "Could not finish loading sessions on {scope} to find {requested_id}. Choose from the list, or reopen Sessions to refresh."
                    )
                } else {
                    format!("Session {requested_id} was not found on {scope}.")
                };
                return choose_notice(String::new(), notice);
            }
        }
    }
    if let Some(id) = id {
        return match transport
            .open_session_with_reason(&id, transport.begin_focus_navigation(&id))
            .await
        {
            Ok(()) => Route::Session { id: id.into() }.into(),
            Err(reason) => choose_notice(
                String::new(),
                format!("Could not open session {id}: {reason}"),
            ),
        };
    }
    Route::Home.into()
}
