//! Native Switchboard desktop composition over the inherited launcher socket.
mod account_switch_dialog;
mod agstui_config;
mod attachment_editor;
mod catalog_loading;
mod chat_recovery;
pub mod cli_arguments;
mod command_access;
mod composer_navigation;
mod desktop_actions;
mod fd3_runtime;
mod fork_question;
mod home_submit;
mod host_commands;
mod notices;
pub mod process_hardening;
mod prompt_delivery;
mod prompt_reason;
mod prompt_wait;
mod reopen_chat;
mod resume_report;
mod selection_recovery;
mod session_picker_rows;
mod session_picker_view;
mod shell_assembly;
#[cfg(test)]
#[path = "../tests/support/shell_schedule.rs"]
mod shell_schedule;
mod shutdown_guard;
mod slash_commands;
mod tab_indicators;
pub use cli_arguments::CliOptions;
pub use fd3_runtime::{run_with_query, run_with_stream};
use notices::toast_notices;
pub use shell_assembly::mount_switchboard_shell;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum StartupError {
    #[error(
        "invalid argument (session requires UUIDv4 or UUIDv7, machine and workspace require UUIDv7)"
    )]
    Arguments,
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
