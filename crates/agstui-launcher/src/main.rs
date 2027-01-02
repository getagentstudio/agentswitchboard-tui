#![forbid(unsafe_code)]
#![deny(clippy::expect_used, clippy::unwrap_used)]
mod byte_relay;
mod child_exec;
use rustix::{process, termios::isatty};
use std::{env, ffi::OsString, io, process::ExitCode};
const USAGE: &str = "agstui [-s|--session UUIDv4|UUIDv7] [--machine UUIDv7] [--workspace UUIDv7]";
fn canonical_uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            14 => matches!(b, b'4' | b'7'),
            19 => matches!(b, b'8' | b'9' | b'a' | b'b'),
            _ => b.is_ascii_digit() || matches!(b, b'a'..=b'f'),
        })
}
fn main() -> ExitCode {
    if let Err(reason) = launch() {
        eprintln!("agstui: {reason}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
#[expect(clippy::disallowed_methods, reason = "T-0368")]
fn launch() -> Result<(), String> {
    let zero = process::Rlimit {
        current: Some(0),
        maximum: Some(0),
    };
    process::setrlimit(process::Resource::Core, zero).map_err(|_| "core limit")?;
    #[cfg(target_os = "linux")]
    process::set_dumpable_behavior(process::DumpableBehavior::NotDumpable)
        .map_err(|_| "dumpable")?;
    process::umask(rustix::fs::Mode::from_raw_mode(0o077));
    let args = parse_args(env::args_os().skip(1))?;
    if let [flag] = args.as_slice() {
        println!("agstui {}", env!("CARGO_PKG_VERSION"));
        if flag == "--help" {
            println!("{USAGE}");
        }
        return Ok(());
    }
    if !isatty(io::stdin()) || !isatty(io::stdout()) {
        return Err("interactive terminal required".into());
    }
    eprintln!("agstui-launcher build=production");
    let start = std::time::Instant::now();
    child_exec::spawn_ui_and_relay(args, || start.elapsed()).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => "launch or relay failed: agstui-ui missing",
        io::ErrorKind::PermissionDenied => "launch or relay failed: check peer permissions",
        _ => "launch or relay failed: check UI and gateway logs",
    })?;
    Ok(())
}
fn parse_args(input: impl Iterator<Item = OsString>) -> Result<Vec<OsString>, String> {
    forward_args(input).map_err(|reason| format!("{reason}\n{USAGE}"))
}
fn forward_args(mut input: impl Iterator<Item = OsString>) -> Result<Vec<OsString>, &'static str> {
    let mut args: Vec<OsString> = Vec::new();
    let info = ["-h", "-V", "--help", "--version"];
    while let Some(flag) = input.next() {
        let flag = flag.to_str().ok_or("invalid argument")?;
        if args.is_empty() && info.contains(&flag) && input.next().is_none() {
            let help = matches!(flag, "-h" | "--help");
            return Ok(vec![if help { "--help" } else { "--version" }.into()]);
        }
        let (key, value) = match flag.split_once('=') {
            Some((key @ ("-s" | "--session" | "--machine"), id)) => (key, OsString::from(id)),
            _ => (flag, input.next().ok_or("invalid argument")?),
        };
        let key = if key == "-s" { "--session" } else { key };
        let id = value.to_str().ok_or("invalid argument")?;
        let id = match key {
            "--session" => id.to_ascii_lowercase(),
            "--machine" | "--workspace" if id.as_bytes().get(14) == Some(&b'7') => id.into(),
            _ => return Err("invalid argument"),
        };
        if args.iter().any(|arg| arg == key) || !canonical_uuid(&id) {
            return Err("invalid argument or UUID");
        }
        args.extend([key.into(), id.into()]);
    }
    Ok(args)
}
#[cfg(test)]
#[path = "main_test.rs"]
mod tests;
