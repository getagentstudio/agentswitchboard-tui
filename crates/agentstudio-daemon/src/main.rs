//! `agentstudio-daemon --config <absolute path to JSON>`: the daemon on the session's Mac as
//! its own process (gw/DEL-02). It loads its ML-DSA-65 identity, checks every read against
//! the ticket authority its config names, bridges admitted reads to the Router, and prints
//! `daemon-ready addr=<local UDP address>` to stderr once it listens.
//!
//! With `central_authority_link` the authority is Central's live ticket authority feed
//! (`sessions/DEL-23`): the daemon starts fenced, prints `daemon-central-authority-ready
//! sync=<id>` each time a feed session is whole and `daemon-central-authority-lost
//! reason=<why>` each time one ends (fenced again until the next is whole). Without it, the
//! keys and fences are the config's own, the staged stand-in.
//!
//! `SIGHUP` reloads sessions and the machine token for the next dial, or the stand-in's
//! fences. A malformed config or a different source or link target leaves everything as
//! it was. `SIGTERM` and `SIGINT` end the process. Nothing it prints carries a
//! key, a ticket or the machine token.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;

use agentstudio_daemon::central_machine_link::run_central_machine_link_with_updates;
use agentstudio_daemon::daemon_bridge_server::{DaemonBridgeConfig, DaemonBridgeServer};
use agentstudio_daemon::daemon_cli_config::{
    DaemonAuthoritySource, DaemonSessionWorkspaceSource, read_daemon_config,
};
use agentstudio_daemon::session_log_workspace_directory::SessionLogWorkspaceDirectory;
use agentstudio_daemon::session_workspace_directory::{
    ReplaceableSessionWorkspaces, SessionWorkspaceDirectory,
};
use agentstudio_link_quiche::{
    DaemonAuthority, LinkClock, MlDsa65DaemonIdentity, NegativeControls, SystemLinkClock,
    TokioLinkClock, WindowProfile,
};
use tokio::signal::unix::{SignalKind, signal};

const USAGE: &str = "Usage: agentstudio-daemon --config <absolute path to JSON>";

fn config_path(arguments: Vec<OsString>) -> Result<PathBuf, &'static str> {
    match <[OsString; 2]>::try_from(arguments) {
        Ok([flag, path]) if flag == "--config" => Ok(PathBuf::from(path)),
        _ => Err(USAGE),
    }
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

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = config_path(std::env::args_os().skip(1).collect())?;
    // Installed first, so a SIGHUP that arrives while starting never ends the process.
    let mut hangup = signal(SignalKind::hangup())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let launch = read_daemon_config(&path)?;
    // The process's one clock, made here and passed down.
    let clock: Arc<dyn LinkClock> = match launch.utc_origin_unix_ms {
        Some(origin) => Arc::new(TokioLinkClock::starting_now(origin)),
        None => Arc::new(SystemLinkClock::starting_now()),
    };
    let identity = MlDsa65DaemonIdentity::load(&launch.certificate, &launch.private_key)?;
    let machine_id = launch.machine_text();
    let (key_set, fence) = launch.starting_authority()?;
    let authority = DaemonAuthority::new(
        clock.clone(),
        launch.machine_id,
        launch.organization_id,
        key_set,
        fence,
    );
    let central = match launch.authority {
        DaemonAuthoritySource::CentralMachineLink(initial) => {
            let initial_url = initial.url.clone();
            let initial_target = initial.target_machine_id.clone();
            let (tx, rx) = tokio::sync::watch::channel(initial);
            let feed = FeedTask(tokio::spawn(run_central_machine_link_with_updates(
                rx,
                authority.clone(),
                |event| eprintln!("{event}"),
            )));
            Some((initial_url, initial_target, tx, feed))
        }
        DaemonAuthoritySource::ConfigFile { .. } => None,
    };
    let (workspaces, directory) = ActiveSessionWorkspaces::start(launch.session_workspaces);
    let daemon = DaemonBridgeServer::start(
        DaemonBridgeConfig {
            bind: launch.bind,
            router: launch.router,
            machine_id,
            authority: authority.clone(),
            serving_generation: launch.serving_generation,
            directory,
            clock,
            profile: WindowProfile::Narrow,
            controls: NegativeControls::none(),
        },
        &identity,
    )
    .await?;
    eprintln!("daemon-ready addr={}", daemon.address);

    loop {
        tokio::select! {
            _ = hangup.recv() => match read_daemon_config(&path) {
                Ok(next) => match (&central, next.authority) {
                    (Some((url, target, tx, _)), DaemonAuthoritySource::CentralMachineLink(settings)) => {
                        if settings.url != *url || settings.target_machine_id != *target {
                            eprintln!("daemon-reload-refused reason=the central link target changed");
                            continue;
                        }
                        let sessions = match workspaces.reload(next.session_workspaces) {
                            Ok(replaced) => replaced,
                            Err(reason) => {
                                eprintln!("daemon-reload-refused reason={reason}");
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
                        eprintln!("daemon-reloaded {changed}");
                    }
                    (None, DaemonAuthoritySource::ConfigFile { fence: next_fence, .. }) => {
                        let changed = match workspaces.reload(next.session_workspaces) {
                            Ok(true) => "fences-and-sessions",
                            Ok(false) => "fences",
                            Err(reason) => {
                                eprintln!("daemon-reload-refused reason={reason}");
                                continue;
                            }
                        };
                        // Wakes every connection, so a read the new fences cut releases
                        // nothing more.
                        authority.update_fence(|fence| *fence = next_fence);
                        eprintln!("daemon-reloaded {changed}");
                    }
                    _ => eprintln!("daemon-reload-refused reason=the authority source changed"),
                },
                Err(error) => eprintln!("daemon-reload-refused reason={error}"),
            },
            _ = terminate.recv() => break,
            _ = interrupt.recv() => break,
        }
    }
    Ok(())
}

/// The feed task, stopped when the daemon ends.
struct FeedTask(tokio::task::JoinHandle<()>);

impl Drop for FeedTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}
