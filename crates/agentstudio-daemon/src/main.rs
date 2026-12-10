//! `agentstudio-daemon --config <absolute path to JSON>`: the daemon on the session's Mac as
//! its own process (gw/DEL-02). It loads its ML-DSA-65 identity, checks every read against
//! the ticket authority its config gives, bridges admitted reads to the Router, and prints
//! `daemon-ready addr=<local UDP address>` to stderr once it listens.
//!
//! `SIGHUP` reads the config again and replaces the fences and the session table (the
//! staged stand-in for Central's pushed revocations); a config that no longer parses leaves
//! both as they were. `SIGTERM` and `SIGINT` end the process. Nothing it prints carries a
//! key or a ticket.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;

use agentstudio_daemon::daemon_bridge_server::{DaemonBridgeConfig, DaemonBridgeServer};
use agentstudio_daemon::daemon_cli_config::read_daemon_config;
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
    let authority = DaemonAuthority::new(
        clock.clone(),
        launch.machine_id,
        launch.organization_id,
        launch.key_set,
        launch.reloadable.fence,
    );
    let directory = ReplaceableSessionWorkspaces::new(launch.reloadable.sessions);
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
                Ok(next) => {
                    directory.replace(next.reloadable.sessions);
                    // Wakes every connection, so a read the new fences cut releases nothing more.
                    authority.update_fence(|fence| *fence = next.reloadable.fence);
                    eprintln!("daemon-reloaded fences-and-sessions");
                }
                Err(error) => eprintln!("daemon-reload-refused reason={error}"),
            },
            _ = terminate.recv() => break,
            _ = interrupt.recv() => break,
        }
    }
    Ok(())
}
