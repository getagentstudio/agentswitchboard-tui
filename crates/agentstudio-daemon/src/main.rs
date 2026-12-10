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
//! `SIGHUP` reads the config again and replaces the session table, and, on the stand-in, the
//! fences too; a config that no longer parses, or names another authority source, leaves
//! everything as it was. `SIGTERM` and `SIGINT` end the process. Nothing it prints carries a
//! key, a ticket or the machine token.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;

use agentstudio_daemon::central_machine_link::run_central_machine_link;
use agentstudio_daemon::daemon_bridge_server::{DaemonBridgeConfig, DaemonBridgeServer};
use agentstudio_daemon::daemon_cli_config::{DaemonAuthoritySource, read_daemon_config};
use agentstudio_daemon::session_workspace_directory::ReplaceableSessionWorkspaces;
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
    let on_central_link = matches!(
        launch.authority,
        DaemonAuthoritySource::CentralMachineLink(_)
    );
    let _feed = match launch.authority.clone() {
        DaemonAuthoritySource::CentralMachineLink(settings) => Some(FeedTask(tokio::spawn(
            run_central_machine_link(settings, authority.clone(), |event| eprintln!("{event}")),
        ))),
        DaemonAuthoritySource::ConfigFile { .. } => None,
    };
    let directory = ReplaceableSessionWorkspaces::new(launch.sessions);
    let daemon = DaemonBridgeServer::start(
        DaemonBridgeConfig {
            bind: launch.bind,
            router: launch.router,
            machine_id,
            authority: authority.clone(),
            serving_generation: launch.serving_generation,
            directory: Arc::new(directory.clone()),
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
                Ok(next) => match (on_central_link, next.authority) {
                    (true, DaemonAuthoritySource::CentralMachineLink(_)) => {
                        directory.replace(next.sessions);
                        eprintln!("daemon-reloaded sessions");
                    }
                    (false, DaemonAuthoritySource::ConfigFile { fence: next_fence, .. }) => {
                        directory.replace(next.sessions);
                        // Wakes every connection, so a read the new fences cut releases
                        // nothing more.
                        authority.update_fence(|fence| *fence = next_fence);
                        eprintln!("daemon-reloaded fences-and-sessions");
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
