//! Static compatibility check run only after the release binaries have been signed.
use agentstudio_gateway::peer_auth::launcher_policy;
use local_peer_auth::{PeerAuthError, verify_executable_on_disk};
use std::path::Path;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [launcher, relay, ui] = args.as_slice() else {
        return Err("expected release launcher, test relay and release UI".into());
    };
    let policy = launcher_policy();
    if policy.identifier != "dev.shravansunder.agstui" {
        return Err("expected release policy".into());
    }
    verify_executable_on_disk(Path::new(launcher), &policy)?;
    for refused in [relay, ui] {
        if !matches!(
            verify_executable_on_disk(Path::new(refused), &policy),
            Err(PeerAuthError::Rejected)
        ) {
            return Err("release policy did not reject a non-launcher".into());
        }
    }
    println!("release-launcher-accepted relay-and-ui-rejected");
    Ok(())
}
