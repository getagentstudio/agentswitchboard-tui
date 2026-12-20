use agstui_native_ui::{
    StartupError,
    cli_arguments::{self, Invocation},
    process_hardening, run_native_ui,
};
use std::process::ExitCode;

fn launch() -> Result<(), StartupError> {
    process_hardening::apply()?;
    match cli_arguments::parse(std::env::args_os().skip(1))? {
        Invocation::Launch(options) => {
            process_hardening::require_terminal()?;
            run_native_ui(options)
        }
        flag => {
            println!("agstui {}", env!("CARGO_PKG_VERSION"));
            if flag == Invocation::Help {
                println!("agstui [--session UUIDv7] [--workspace UUIDv7]");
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
