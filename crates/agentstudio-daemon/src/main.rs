//! `agentstudio-daemon`: the daemon on the session's Mac as its own process (gw/DEL-02). With
//! no arguments (or `--auto`) it serves the Mac the local Router is enrolled as; `--config`
//! names a JSON file instead. It generates its ML-DSA-65 identity, checks every read against
//! its ticket authority, bridges admitted reads to the Router, and prints
//! `daemon-ready addr=<local UDP address>` to stderr once it listens.
//!
//! The Router broker or a direct Central link supplies authority. Static authority
//! and file workspace bindings are limited to explicitly staged builds.
//! SIGHUP never switches source, machine, organization or person.

use agentstudio_daemon::central_person_authority_link::run_person_authority_link;
use agentstudio_daemon::machine_link_settings::MachineLinkSettings;
use agentstudio_daemon::person_authority_settings::{
    PersonAuthoritySettings, UnconfiguredProvider,
};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::watch;

use agentstudio_daemon::central_machine_link::run_central_machine_link_with_updates;
use agentstudio_daemon::daemon_auto_launch::{DaemonLaunchSource, parse_daemon_arguments};
use agentstudio_daemon::daemon_bridge_server::{DaemonBridgeConfig, DaemonBridgeServer};
use agentstudio_daemon::daemon_broker_reload::evaluate_broker_reload;
use agentstudio_daemon::daemon_cli_config::{
    DaemonAuthoritySource, DaemonLaunchMode, DaemonSessionWorkspaceSource,
    RouterBrokerDaemonConfig, read_daemon_config,
};
use agentstudio_daemon::daemon_telemetry::format_quic_config_line;
use agentstudio_daemon::session_log_workspace_directory::SessionLogWorkspaceDirectory;
use agentstudio_daemon::session_workspace_directory::{
    ReplaceableSessionWorkspaces, SessionWorkspaceDirectory,
};
use agentstudio_daemon::{status_line, status_output::write_status_line};
use agentstudio_link_quiche::{
    DaemonAuthority, LinkClock, MlDsa65DaemonIdentity, NegativeControls, SystemLinkClock,
    TokioLinkClock, WindowProfile,
};
use agentstudio_router_broker::peer_transport::{BrokerEndpoint, MacOsPeerAuthenticator};
use tokio::signal::unix::{SignalKind, signal};

/// The Router's broker, trusted by its code signature.
fn router_broker_endpoint(broker: &RouterBrokerDaemonConfig) -> std::io::Result<BrokerEndpoint> {
    Ok(BrokerEndpoint {
        path: broker.socket_paths()?.broker,
        authenticator: Arc::new(MacOsPeerAuthenticator::for_local_client()),
    })
}

enum ActiveSessionWorkspaces {
    ConfigSessions(ReplaceableSessionWorkspaces),
    SessionLog(PathBuf),
}

impl ActiveSessionWorkspaces {
    fn start(source: DaemonSessionWorkspaceSource) -> (Self, Arc<dyn SessionWorkspaceDirectory>) {
        match source {
            DaemonSessionWorkspaceSource::ConfigSessions(table) => {
                let directory = ReplaceableSessionWorkspaces::new(table);
                (Self::ConfigSessions(directory.clone()), Arc::new(directory))
            }
            DaemonSessionWorkspaceSource::SessionLog(path) => {
                let directory = SessionLogWorkspaceDirectory::new(path.clone());
                (Self::SessionLog(path), Arc::new(directory))
            }
        }
    }

    /// Called only after the authority source and target have been checked.
    /// Returns whether a static table was replaced.
    fn reload(&self, next: DaemonSessionWorkspaceSource) -> Result<bool, &'static str> {
        match (self, next) {
            (
                Self::ConfigSessions(current),
                DaemonSessionWorkspaceSource::ConfigSessions(table),
            ) => {
                current.replace(table);
                Ok(true)
            }
            (Self::SessionLog(path), DaemonSessionWorkspaceSource::SessionLog(next_path)) => {
                if next_path != *path {
                    return Err("the session log path changed");
                }
                Ok(false)
            }
            _ => Err("the session workspace source changed"),
        }
    }
}

enum ActiveFeed {
    Machine(watch::Sender<MachineLinkSettings>, FeedTask),
    Person(PersonAuthoritySettings, watch::Sender<()>, FeedTask),
    #[cfg(feature = "staged-authority")]
    Static,
}

fn start_person(
    settings: PersonAuthoritySettings,
    authority: DaemonAuthority,
    rx: watch::Receiver<()>,
) -> FeedTask {
    #[cfg(feature = "staged-bearer-file")]
    if settings.bearer_file.is_some() {
        use agentstudio_daemon::person_authority_settings::RuntimeFileSingleUseBearerProvider;
        return FeedTask(tokio::spawn(run_person_authority_link(
            settings,
            authority,
            rx,
            RuntimeFileSingleUseBearerProvider,
        )));
    }
    FeedTask(tokio::spawn(run_person_authority_link(
        settings,
        authority,
        rx,
        UnconfiguredProvider,
    )))
}

fn main() -> std::process::ExitCode {
    match launch_daemon() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            status_line!("daemon-refused reason={error}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn launch_daemon() -> Result<(), Box<dyn std::error::Error>> {
    use rustix::process::{Resource, Rlimit, setrlimit, umask};
    setrlimit(
        Resource::Core,
        Rlimit {
            current: Some(0),
            maximum: Some(0),
        },
    )?;
    #[cfg(target_os = "linux")]
    rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)?;
    umask(rustix::fs::Mode::from_raw_mode(0o077));
    #[cfg(not(feature = "staged-authority"))]
    let features = "none";
    #[cfg(all(feature = "staged-authority", not(feature = "staged-bearer-file")))]
    let features = "staged-authority";
    #[cfg(feature = "staged-bearer-file")]
    let features = "staged-authority,staged-bearer-file";
    status_line!("daemon-build staged={features}");
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(serve_daemon())
}

async fn serve_daemon() -> Result<(), Box<dyn std::error::Error>> {
    let source = parse_daemon_arguments(std::env::args_os().skip(1).collect())?;
    // Installed first, so a SIGHUP that arrives while starting never ends the process.
    let mut hangup = signal(SignalKind::hangup())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut stats_dump = signal(SignalKind::user_defined2())?;
    // The process's one clock, made here and passed down.
    let (launch, clock): (_, Arc<dyn LinkClock>) = match &source {
        DaemonLaunchSource::ConfigFile(path) => {
            let launch = read_daemon_config(path)?;
            match launch.utc_origin_unix_ms {
                Some(origin) => (launch, Arc::new(TokioLinkClock::starting_now(origin))),
                None => (launch, Arc::new(SystemLinkClock::starting_now())),
            }
        }
        DaemonLaunchSource::LocalEnrollment(options) => {
            let clock = SystemLinkClock::starting_now();
            let endpoint = router_broker_endpoint(options.broker())?;
            let launch = tokio::select! {
                _ = terminate.recv() => return Ok(()),
                _ = interrupt.recv() => return Ok(()),
                launch = options.discover_launch(&endpoint, &clock) => launch?,
            };
            (launch, Arc::new(clock))
        }
    };
    let identity = MlDsa65DaemonIdentity::generate_ephemeral()?;
    let machine_id = launch.machine_text();
    let (key_set, fence) = launch.starting_authority()?;
    let authority = DaemonAuthority::new(
        clock.clone(),
        launch.machine_id,
        launch.organization_id,
        key_set,
        fence,
    );
    let direct = match launch.mode {
        DaemonLaunchMode::Direct(settings) => settings,
        DaemonLaunchMode::RouterBroker(ref broker) => {
            use agentstudio_daemon::{
                broker_peer_registration::DaemonPeerRegistrationClient,
                daemon_bridge_server::RegisteredDaemonConfig,
            };
            let endpoint = router_broker_endpoint(broker)?;
            let registration = DaemonPeerRegistrationClient {
                endpoint: endpoint.clone(),
                machine_id: uuid::Uuid::from_bytes(*launch.machine_id.as_bytes()),
                organization_id: uuid::Uuid::from_bytes(*launch.organization_id.as_bytes()),
            };
            let (stats_requested, stats_ticks) = watch::channel(0_u64);
            let stop = async {
                // A reload may wait on the Router, so the stop signals stay in the same select.
                let mut reload_due = false;
                loop {
                    tokio::select! {
                        _ = terminate.recv()=>break,
                        _ = interrupt.recv()=>break,
                        Some(()) = stats_dump.recv() => stats_requested.send_modify(|tick| *tick = tick.wrapping_add(1)),
                        _ = hangup.recv()=>reload_due = true,
                        next = source.read_again(&endpoint, clock.as_ref()), if reload_due => {
                            reload_due = false;
                            match next {
                                Ok(next) => match evaluate_broker_reload(&launch, broker, &next) {
                                    Ok(()) => status_line!("daemon-reloaded unchanged"),
                                    Err(reason) => status_line!("daemon-reload-refused reason={reason}"),
                                },
                                Err(error)=>status_line!("daemon-reload-refused reason={error}"),
                            }
                        }
                    }
                }
            };
            let config = RegisteredDaemonConfig {
                bind: launch.bind,
                machine_id,
                authority,
                profile: WindowProfile::Narrow,
                controls: NegativeControls::none(),
            };
            DaemonBridgeServer::serve_registered_with_telemetry(
                config,
                &identity,
                registration,
                stop,
                stats_ticks,
                write_status_line,
                |addr| status_line!("daemon-ready addr={addr}"),
            )
            .await?;
            return Ok(());
        }
    };
    let DaemonLaunchSource::ConfigFile(path) = &source else {
        return Err("an automatic launch always registers through the Router".into());
    };
    let central = match direct.authority {
        DaemonAuthoritySource::CentralMachineLink(initial) => {
            let (tx, rx) = tokio::sync::watch::channel(initial);
            let feed = FeedTask(tokio::spawn(run_central_machine_link_with_updates(
                rx,
                authority.clone(),
                |event| status_line!("{event}"),
            )));
            ActiveFeed::Machine(tx, feed)
        }
        DaemonAuthoritySource::CentralPersonAuthorityLink(initial) => {
            let (tx, rx) = watch::channel(());
            let task = start_person(initial.clone(), authority.clone(), rx);
            ActiveFeed::Person(initial, tx, task)
        }
        #[cfg(feature = "staged-authority")]
        DaemonAuthoritySource::ConfigFile { .. } => ActiveFeed::Static,
    };
    let (workspaces, directory) = ActiveSessionWorkspaces::start(direct.session_workspaces);
    let daemon = DaemonBridgeServer::start(
        DaemonBridgeConfig {
            bind: launch.bind,
            router: direct.router,
            machine_id,
            authority: authority.clone(),
            serving_generation: direct.serving_generation,
            directory,
            clock,
            profile: WindowProfile::Narrow,
            controls: NegativeControls::none(),
        },
        &identity,
    )
    .await?;
    if let Some(path) = direct.peer_public_key_out {
        let diagnostic = agentstudio_daemon::peer_diagnostic::PeerDiagnostic::for_listener(
            daemon.address,
            direct.serving_generation,
            uuid::Uuid::from_bytes(*launch.machine_id.as_bytes()),
            uuid::Uuid::from_bytes(*launch.organization_id.as_bytes()),
            &identity,
        );
        tokio::task::spawn_blocking(move || diagnostic.publish(&path)).await??;
    }
    drop(identity);
    status_line!("{}", format_quic_config_line(daemon.receipt()));
    status_line!("daemon-ready addr={}", daemon.address);

    loop {
        tokio::select! {
            _ = hangup.recv() => match read_daemon_config(path) {
                Ok(next) => {
                    let DaemonLaunchMode::Direct(settings)=next.mode else {
                        status_line!("daemon-reload-refused reason=the authority source changed");
                        continue;
                    };
                    let next_workspaces=settings.session_workspaces;
                    match (&central, settings.authority) {
                    (ActiveFeed::Person(initial,tx,_task),DaemonAuthoritySource::CentralPersonAuthorityLink(settings))=>{
                        if initial!=&settings || next.machine_id!=launch.machine_id || next.organization_id!=launch.organization_id {
                            status_line!("daemon-reload-refused reason=the central link target changed");
                            continue;
                        }
                        if let Err(reason)=workspaces.reload(next_workspaces){
                            status_line!("daemon-reload-refused reason={reason}");
                            continue;
                        }
                        if authority.fence().feed_epoch.is_some(){
                            status_line!("daemon-reload-skipped reason=person-authority-feed-already-ready");
                        }else if tx.send(()).is_err(){
                            status_line!("daemon-reload-refused reason=provider-closed");
                        }
                    }
                    (ActiveFeed::Machine(tx,_task), DaemonAuthoritySource::CentralMachineLink(settings)) => {
                        if settings.url != tx.borrow().url || settings.target_machine_id != tx.borrow().target_machine_id || next.organization_id!=launch.organization_id {
                            status_line!("daemon-reload-refused reason=the central link target changed");
                            continue;
                        }
                        let sessions = match workspaces.reload(next_workspaces) {
                            Ok(replaced) => replaced,
                            Err(reason) => {
                                status_line!("daemon-reload-refused reason={reason}");
                                continue;
                            }
                        };
                        let token_changed = tx.borrow().machine_token != settings.machine_token;
                        if token_changed {
                            let _ = tx.send(settings);
                        }
                        let changed = match (token_changed, sessions) {
                            (true, true) => "central-link-and-sessions",
                            (false, true) => "sessions",
                            (true, false) => "central-link",
                            (false, false) => "unchanged",
                        };
                        status_line!("daemon-reloaded {changed}");
                    }
                    #[cfg(feature="staged-authority")]
                    (ActiveFeed::Static, DaemonAuthoritySource::ConfigFile { fence: next_fence, .. }) => {
                        if next.machine_id!=launch.machine_id || next.organization_id!=launch.organization_id {
                            status_line!("daemon-reload-refused reason=the central link target changed");
                            continue;
                        }
                        let changed = match workspaces.reload(next_workspaces) {
                            Ok(true) => "fences-and-sessions",
                            Ok(false) => "fences",
                            Err(reason) => {
                                status_line!("daemon-reload-refused reason={reason}");
                                continue;
                            }
                        };
                        // Wakes every connection, so a read the new fences cut releases
                        // nothing more.
                        authority.update_fence(|fence| *fence = next_fence);
                        status_line!("daemon-reloaded {changed}");
                    }
                    _ => status_line!("daemon-reload-refused reason=the authority source changed"),
                }},
                Err(error) => status_line!("daemon-reload-refused reason={error}"),
            },
            _ = terminate.recv() => break,
            _ = interrupt.recv() => break,
            Some(()) = stats_dump.recv() => status_line!("{}", daemon.stats_line()),
        }
    }
    status_line!("{}", daemon.stats_line());
    daemon.shutdown().await;
    Ok(())
}

/// The feed task, stopped when the daemon ends.
struct FeedTask(tokio::task::JoinHandle<()>);

impl Drop for FeedTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}
