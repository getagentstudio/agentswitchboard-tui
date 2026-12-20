use crate::StartupError;
use rustix::{process, termios::isatty};
use std::io;

pub fn check_forbidden_env(lookup: impl Fn(&str) -> bool) -> Result<(), StartupError> {
    for key in [
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "SSLKEYLOGFILE",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "OPENCODE_*",
        "XDG_*",
    ] {
        if lookup(key) || lookup(&key.to_ascii_lowercase()) {
            return Err(StartupError::Environment);
        }
    }
    Ok(())
}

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
    check_forbidden_env(|key| match key.strip_suffix('*') {
        Some(prefix) => std::env::vars_os()
            .any(|(name, _)| name.as_encoded_bytes().starts_with(prefix.as_bytes())),
        None => std::env::var_os(key).is_some(),
    })
}
pub fn require_terminal() -> Result<(), StartupError> {
    (isatty(io::stdin()) && isatty(io::stdout()))
        .then_some(())
        .ok_or(StartupError::Terminal)
}
#[cfg(test)]
#[path = "process_hardening_test.rs"]
mod tests;
