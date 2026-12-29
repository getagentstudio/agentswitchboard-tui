use crate::StartupError;
use std::ffi::OsString;
use uuid::{Uuid, Variant, Version};

#[derive(Default, Debug, PartialEq, Eq)]
pub struct CliOptions {
    /// The Mac that holds `session`, when the same session ID could name another Mac's.
    pub machine: Option<Uuid>,
    pub session: Option<Uuid>,
    pub workspace: Option<Uuid>,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Invocation {
    Help,
    Version,
    Launch(CliOptions),
}

pub fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Invocation, StartupError> {
    let mut options = CliOptions::default();
    while let Some(flag) = args.next() {
        let flag = flag.to_str().ok_or(StartupError::Arguments)?;
        let (name, inline) = match flag.split_once('=') {
            Some((name @ ("--session" | "--machine"), value)) => (name, Some(value)),
            _ => (flag, None),
        };
        let session = name == "--session";
        let slot = match name {
            "--help" | "--version" | "-h" | "-V"
                if options == CliOptions::default() && args.next().is_none() =>
            {
                return Ok(if matches!(name, "--help" | "-h") {
                    Invocation::Help
                } else {
                    Invocation::Version
                });
            }
            "--session" if options.session.is_none() => &mut options.session,
            "--machine" if options.machine.is_none() => &mut options.machine,
            "--workspace" if options.workspace.is_none() => &mut options.workspace,
            _ => return Err(StartupError::Arguments),
        };
        let text = inline
            .map(OsString::from)
            .or_else(|| args.next())
            .and_then(|v| v.into_string().ok())
            .ok_or(StartupError::Arguments)?;
        let text = if session {
            text.to_ascii_lowercase()
        } else {
            text
        };
        let id = Uuid::parse_str(&text).map_err(|_| StartupError::Arguments)?;
        if !(id.get_version() == Some(Version::SortRand)
            || session && id.get_version() == Some(Version::Random))
            || id.get_variant() != Variant::RFC4122
            || id.to_string() != text
        {
            return Err(StartupError::Arguments);
        }
        *slot = Some(id);
    }
    Ok(Invocation::Launch(options))
}
#[cfg(test)]
#[path = "cli_arguments_hegel_test.rs"]
mod campaign;
#[cfg(test)]
#[path = "cli_arguments_test.rs"]
mod tests;

pub(crate) fn launch_home() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME").map(Into::into)
}
