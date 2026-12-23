use crate::StartupError;
use std::ffi::OsString;
use uuid::{Uuid, Variant, Version};

#[derive(Default, Debug, PartialEq, Eq)]
pub struct CliOptions {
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
        let name = flag.to_str().ok_or(StartupError::Arguments)?;
        let inline = name.strip_prefix("--session=");
        let session = name == "--session" || inline.is_some();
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
            _ if session && options.session.is_none() => &mut options.session,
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
