//! Pause-only wake watcher for `<router_root>/broker/person-login-ready` (`R16`).
//!
//! Performs zero syscalls while `LoginPauseCoordinator` is `Active`. On entering
//! `Paused`, checks the marker file immediately against the pre-attempt baseline
//! captured right before dialing `mint.sock`, then polls every `2 s` on the
//! gateway's injected `LinkClock` until the marker changes or the pause clears.
//! Never calls `mint.sock`, Keychain, or the network, and never logs file contents.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use agentstudio_gateway_core::remote::login_pause::LoginPauseCoordinator;
use agentstudio_link_quiche::LinkClock;
use rustix::fs::{CWD, FileType, Mode, OFlags, fstat, openat};
use uuid::Uuid;

/// Poll interval on the injected `LinkClock` while `LoginPaused`.
pub const LOGIN_MARKER_POLL_INTERVAL: Duration = Duration::from_secs(2);

const MAX_MARKER_BYTES: u64 = 128;

/// Safely reads and parses the non-secret UUIDv7 wake marker written by
/// `codex-router central login`. Missing, symlinked, non-regular, unreadable,
/// oversized, or malformed files return `None`.
pub fn read_login_ready_marker(path: &Path) -> Option<Uuid> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let fd = openat(CWD, path, flags, Mode::empty()).ok()?;
    let stat = fstat(&fd).ok()?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return None;
    }
    let size = u64::try_from(stat.st_size).ok()?;
    if size == 0 || size > MAX_MARKER_BYTES {
        return None;
    }
    let file = std::fs::File::from(fd);
    let mut text = String::new();
    file.take(MAX_MARKER_BYTES).read_to_string(&mut text).ok()?;
    text.trim().parse::<Uuid>().ok()
}

/// Watches `marker_path` only while `login_pause` is paused, raising one
/// coalesced wake when the file's UUID differs from the pre-attempt baseline.
pub async fn watch_person_login_ready(
    marker_path: PathBuf,
    clock: Arc<dyn LinkClock>,
    login_pause: Arc<LoginPauseCoordinator>,
) {
    watch_person_login_ready_with_reader(clock, login_pause, move || {
        read_login_ready_marker(&marker_path)
    })
    .await;
}

pub(crate) async fn watch_person_login_ready_with_reader<F>(
    clock: Arc<dyn LinkClock>,
    login_pause: Arc<LoginPauseCoordinator>,
    mut read_marker: F,
) where
    F: FnMut() -> Option<Uuid>,
{
    let mut pause_rx = login_pause.subscribe_pause();
    loop {
        let current = *pause_rx.borrow_and_update();
        let Some((generation, baseline)) = current else {
            // Active: zero file reads while signed in.
            if pause_rx.changed().await.is_err() {
                return;
            }
            continue;
        };
        // Immediate check on pause entry catches logins completed during the failing mint.
        if read_marker() != baseline {
            let _ = login_pause.wake_for_generation(generation);
            if pause_rx.changed().await.is_err() {
                return;
            }
            continue;
        }
        loop {
            let next_poll = clock.now().after(LOGIN_MARKER_POLL_INTERVAL);
            tokio::select! {
                biased;
                changed = pause_rx.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    break;
                }
                () = clock.sleep_until(next_poll) => {
                    if read_marker() != baseline {
                        let _ = login_pause.wake_for_generation(generation);
                        break;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "person_login_watch_test.rs"]
mod tests;
