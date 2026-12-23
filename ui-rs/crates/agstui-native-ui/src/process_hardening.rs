use crate::StartupError;
use rustix::{process, termios::isatty};
use std::io;

/// Disables core dumps and makes new files owner-only. The launcher hands this
/// process an explicit allowlisted environment, so no variable is refused here.
pub fn apply() -> Result<(), StartupError> {
    let zero = process::Rlimit {
        current: Some(0),
        maximum: Some(0),
    };
    process::setrlimit(process::Resource::Core, zero).map_err(|_| StartupError::Hardening)?;
    #[cfg(target_os = "linux")]
    process::set_dumpable_behavior(process::DumpableBehavior::NotDumpable)
        .map_err(|_| StartupError::Hardening)?;
    process::umask(rustix::fs::Mode::from_raw_mode(0o077));
    Ok(())
}
pub fn require_terminal() -> Result<(), StartupError> {
    (isatty(io::stdin()) && isatty(io::stdout()))
        .then_some(())
        .ok_or(StartupError::Terminal)
}
