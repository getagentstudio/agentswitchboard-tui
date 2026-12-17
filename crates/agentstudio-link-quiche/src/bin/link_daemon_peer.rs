//! The daemon end of V8's signed real-socket pair, as its own process:
//! stock tokio-quiche with BBR v2 and a scripted source in place of the
//! Router. It prints `LISTENING <addr>` and `RECEIPT <settings>`, serves until
//! its standard input closes, then prints `TRACKED_PEAK <bytes>`.
//!
//! `link-daemon-peer --bind 127.0.0.1:0 --profile narrow --identity-dir DIR`

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use agentstudio_link_quiche::scripted_peer::{PeerSource, argument, parse_profile};
use agentstudio_link_quiche::{
    DaemonHandle, NegativeControls, SystemLinkClock, start_daemon, write_tls_identity,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let arguments: Vec<String> = std::env::args().collect();
    let bind = argument(&arguments, "--bind")
        .unwrap_or_else(|| "127.0.0.1:0".to_owned())
        .parse()?;
    let profile = parse_profile(&argument(&arguments, "--profile").unwrap_or_default())
        .ok_or("--profile narrow|wide|tight-shared")?;
    let identity_dir =
        PathBuf::from(argument(&arguments, "--identity-dir").ok_or("--identity-dir")?);
    let identity = write_tls_identity(&identity_dir)?;
    let handle = DaemonHandle::new(
        Arc::new(Mutex::new(PeerSource::default())),
        NegativeControls::none(),
    );
    // The process's one clock, made here and passed down.
    let clock = Arc::new(SystemLinkClock::starting_now());
    let server = start_daemon(bind, profile, handle.clone(), &identity, clock).await?;
    let mut stdout = std::io::stdout();
    writeln!(stdout, "LISTENING {}", server.local_addr)?;
    writeln!(stdout, "RECEIPT {}", server.receipt.summary())?;
    stdout.flush()?;
    // Serve until the launching test closes our standard input.
    tokio::task::spawn_blocking(|| {
        let mut sink = Vec::new();
        std::io::stdin().read_to_end(&mut sink)
    })
    .await??;
    writeln!(stdout, "TRACKED_PEAK {}", handle.stats().peak_tracked_bytes)?;
    stdout.flush()?;
    Ok(())
}
