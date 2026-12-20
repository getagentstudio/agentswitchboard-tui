use crate::StartupError;
use rustix::{process, termios::isatty};
use std::io;

const FORBIDDEN: &[&str] = &[
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "SSLKEYLOGFILE",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "OPENCODE_*",
    "XDG_*",
];

/// A boolean lookup cannot enumerate names. Probe case variants of the fixed
/// patterns only. Process startup can instead fold each incoming name once.
pub fn check_forbidden_env(lookup: impl Fn(&str) -> bool) -> Result<(), StartupError> {
    fn matches_case(lookup: &impl Fn(&str) -> bool, prefix: &mut String, rest: &[u8]) -> bool {
        let Some((&next, tail)) = rest.split_first() else {
            return lookup(prefix);
        };
        prefix.push(char::from(next.to_ascii_uppercase()));
        let found = matches_case(lookup, prefix, tail);
        prefix.pop();
        if found || !next.is_ascii_alphabetic() {
            return found;
        }
        prefix.push(char::from(next.to_ascii_lowercase()));
        let found = matches_case(lookup, prefix, tail);
        prefix.pop();
        found
    }

    let mut prefix = String::new();
    if FORBIDDEN
        .iter()
        .any(|key| matches_case(&lookup, &mut prefix, key.as_bytes()))
    {
        return Err(StartupError::Environment);
    }
    Ok(())
}

pub(crate) fn check_environment_names(
    names: impl Iterator<Item = std::ffi::OsString>,
) -> Result<(), StartupError> {
    for name in names {
        let name = name.to_ascii_uppercase();
        if FORBIDDEN.iter().any(|key| match key.strip_suffix('*') {
            Some(prefix) => name.as_encoded_bytes().starts_with(prefix.as_bytes()),
            None => name == *key,
        }) {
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
    check_environment_names(std::env::vars_os().map(|(name, _)| name))
}
pub fn require_terminal() -> Result<(), StartupError> {
    (isatty(io::stdin()) && isatty(io::stdout()))
        .then_some(())
        .ok_or(StartupError::Terminal)
}
#[cfg(test)]
#[path = "process_hardening_test.rs"]
mod tests;
