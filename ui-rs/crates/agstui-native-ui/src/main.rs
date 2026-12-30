mod system_link_clock;

use agstui_native_ui::{
    StartupError,
    cli_arguments::{self, Invocation},
    process_hardening, run_with_query,
};
use std::{process::ExitCode, sync::Arc};
use system_link_clock::SystemLinkClock;

const USAGE: &str = "agstui [-s|--session id-or-name] [--machine UUIDv7] [--workspace UUIDv7]";

fn launch() -> Result<(), StartupError> {
    process_hardening::apply()?;
    // Still one thread: take Rex's OSC 7577 token out of the environment before any other
    // thread starts, so no child or library ever sees it.
    let resume_token = local_peer_auth::take_env_var(c"OSC7577_TOKEN");
    match cli_arguments::parse(std::env::args_os().skip(1))? {
        launch @ (Invocation::Launch(_) | Invocation::Lookup(_, _)) => {
            let (options, query) = match launch {
                Invocation::Launch(options) => (options, None),
                Invocation::Lookup(options, query) => (options, Some(query)),
                _ => return Err(StartupError::Arguments),
            };
            process_hardening::require_terminal()?;
            let launch_cwd = std::env::current_dir()
                .ok()
                .and_then(|dir| dir.into_os_string().into_string().ok());
            let stream = local_peer_auth::adopt_fd3_socket().map_err(|_| StartupError::Relay)?;
            let app = opentui::App::new(opencode_tui::app::options())
                .map_err(|_| StartupError::TerminalSetup)?;
            // Before any route mounts: OpenTUI drops a report made without the token.
            if let Some(token) = resume_token {
                app.set_program_resume_token(token);
            }
            run_with_query(
                app,
                stream,
                options,
                query,
                Arc::new(SystemLinkClock::starting_now()),
                launch_cwd,
                |_| {},
            )
        }
        flag => {
            println!("agstui {}", env!("CARGO_PKG_VERSION"));
            if flag == Invocation::Help {
                println!("{USAGE}");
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
            if matches!(error, StartupError::Arguments) {
                eprintln!("{USAGE}");
            }
            ExitCode::FAILURE
        }
    }
}
