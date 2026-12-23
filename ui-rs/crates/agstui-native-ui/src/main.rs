mod system_link_clock;

use agstui_native_ui::{
    StartupError,
    cli_arguments::{self, Invocation},
    process_hardening, run_with_stream,
};
use std::{process::ExitCode, sync::Arc};
use system_link_clock::SystemLinkClock;

fn launch() -> Result<(), StartupError> {
    process_hardening::apply()?;
    match cli_arguments::parse(std::env::args_os().skip(1))? {
        Invocation::Launch(options) => {
            process_hardening::require_terminal()?;
            let stream = local_peer_auth::adopt_fd3_socket().map_err(|_| StartupError::Relay)?;
            let app = opentui::App::new(opencode_tui::app::options())
                .map_err(|_| StartupError::TerminalSetup)?;
            run_with_stream(
                app,
                stream,
                options,
                Arc::new(SystemLinkClock::starting_now()),
                |_| {},
            )
        }
        flag => {
            println!("agstui {}", env!("CARGO_PKG_VERSION"));
            if flag == Invocation::Help {
                println!("agstui [--session UUIDv4|UUIDv7] [--workspace UUIDv7]");
            }
            Ok(())
        }
    }
}
fn main() -> ExitCode {
    match launch() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("agstui-ui: {error}");
            ExitCode::FAILURE
        }
    }
}
