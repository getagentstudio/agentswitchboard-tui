//! Native Switchboard desktop composition over the inherited launcher socket.
pub mod cli_arguments;
mod desktop_actions;
mod fd3_runtime;
pub mod process_hardening;
mod shell_assembly;
mod shutdown_guard;
mod system_link_clock;
pub use cli_arguments::CliOptions;
pub use fd3_runtime::{run_native_ui, run_with_stream};
pub use process_hardening::check_forbidden_env;
pub use shell_assembly::mount_switchboard_shell;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum StartupError {
    #[error("invalid argument or UUIDv7")]
    Arguments,
    #[error("unsupported environment override")]
    Environment,
    #[error("process hardening failed")]
    Hardening,
    #[error("interactive terminal required")]
    Terminal,
    #[error("launcher relay disconnected")]
    Relay,
    #[error("terminal unavailable")]
    TerminalSetup,
    #[error("native shell configuration rejected")]
    Shell,
}
