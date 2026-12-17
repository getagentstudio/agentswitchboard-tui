#![forbid(unsafe_code)]
#![deny(clippy::expect_used, clippy::unwrap_used)]
mod byte_relay;
mod child_exec;
use rustix::{process, termios::isatty};
use std::{env, io, process::ExitCode};

fn require_release_hash(hash: [u8; 20], pin: Option<&str>) -> io::Result<()> {
    if cfg!(debug_assertions) {
        return Ok(());
    }
    let actual: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    if Some(actual.as_str()) != pin {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

fn canonical_uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            14 => b == b'7',
            19 => matches!(b, b'8' | b'9' | b'a' | b'b'),
            _ => b.is_ascii_digit() || matches!(b, b'a'..=b'f'),
        })
}
fn main() -> ExitCode {
    match launch() {
        Ok(()) => ExitCode::SUCCESS,
        Err(reason) => {
            eprintln!("agstui: {reason}");
            ExitCode::FAILURE
        }
    }
}
fn launch() -> Result<(), &'static str> {
    let zero = process::Rlimit {
        current: Some(0),
        maximum: Some(0),
    };
    process::setrlimit(process::Resource::Core, zero).map_err(|_| "core limit")?;
    #[cfg(target_os = "linux")]
    process::set_dumpable_behavior(process::DumpableBehavior::NotDumpable)
        .map_err(|_| "dumpable")?;
    process::umask(rustix::fs::Mode::from_raw_mode(0o077));
    let unsafe_keys = "SSL_CERT_FILE SSL_CERT_DIR SSLKEYLOGFILE HTTP_PROXY HTTPS_PROXY ALL_PROXY";
    for key in unsafe_keys.split_ascii_whitespace() {
        if env::var_os(key).is_some() {
            return Err(key);
        }
    }
    let mut args = Vec::new();
    let mut input = env::args_os().skip(1);
    while let Some(flag) = input.next() {
        match flag.to_str() {
            Some("--help" | "--version") if args.is_empty() && input.next().is_none() => {
                println!("agstui {}", env!("CARGO_PKG_VERSION"));
                if flag == "--help" {
                    println!("agstui [--session UUIDv7] [--workspace UUIDv7]")
                }
                return Ok(());
            }
            Some("--session" | "--workspace") if !args.contains(&flag) => {
                let id = input.next().ok_or("invalid UUIDv7")?;
                if !id.to_str().is_some_and(canonical_uuid) {
                    return Err("invalid UUIDv7");
                }
                args.extend([flag, id]);
            }
            _ => return Err("invalid argument"),
        }
    }
    if !isatty(io::stdin()) || !isatty(io::stdout()) {
        return Err("interactive terminal required");
    }
    eprintln!("agstui-launcher build=production");
    let start = std::time::Instant::now();
    child_exec::spawn_ui_and_relay(args, || start.elapsed()).map_err(|_| "launch or relay failed")
}
#[cfg(test)]
#[path = "main_test.rs"]
mod tests;
