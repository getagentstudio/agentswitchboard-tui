#![forbid(unsafe_code)]
#![deny(clippy::expect_used, clippy::unwrap_used)]
mod byte_relay;
mod child_exec;
use rustix::{process, termios::isatty};
use std::{env, ffi::OsString, io, process::ExitCode};
type Checked<T> = Result<T, &'static str>;
fn require_release_hash(hash: [u8; 20], pin: Option<&str>) -> io::Result<()> {
    let actual: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    if !cfg!(debug_assertions) && Some(actual.as_str()) != pin {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}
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
fn launch() -> Checked<()> {
    let zero = process::Rlimit {
        current: Some(0),
        maximum: Some(0),
    };
    process::setrlimit(process::Resource::Core, zero).map_err(|_| "core limit")?;
    #[cfg(target_os = "linux")]
    process::set_dumpable_behavior(process::DumpableBehavior::NotDumpable)
        .map_err(|_| "dumpable")?;
    process::umask(rustix::fs::Mode::from_raw_mode(0o077));
    forbidden_env(|key| env::var_os(key).is_some())?;
    let args = parse_args(env::args_os().skip(1))?;
    if let [flag] = args.as_slice() {
        println!("agstui {}", env!("CARGO_PKG_VERSION"));
        if flag == "--help" {
            println!("agstui [--session UUIDv4|UUIDv7] [--workspace UUIDv7]")
        }
        return Ok(());
    }
    if !isatty(io::stdin()) || !isatty(io::stdout()) {
        return Err("interactive terminal required");
    }
    eprintln!("agstui-launcher build=production");
    let start = std::time::Instant::now();
    child_exec::spawn_ui_and_relay(args, || start.elapsed()).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => "launch or relay failed: agstui-ui missing",
        io::ErrorKind::PermissionDenied => "launch or relay failed: check peer permissions",
        _ => "launch or relay failed: check UI and gateway logs",
    })
}
fn forbidden_env(lookup: impl Fn(&str) -> bool) -> Checked<()> {
    let keys = "SSL_CERT_FILE SSL_CERT_DIR SSLKEYLOGFILE HTTP_PROXY HTTPS_PROXY ALL_PROXY \
                ssl_cert_file ssl_cert_dir sslkeylogfile http_proxy https_proxy all_proxy";
    keys.split_ascii_whitespace()
        .find(|key| lookup(key))
        .map_or(Ok(()), Err)
}
fn parse_args(mut input: impl Iterator<Item = OsString>) -> Checked<Vec<OsString>> {
    let mut args: Vec<OsString> = Vec::new();
    let info = ["-h", "-V", "--help", "--version"];
    while let Some(flag) = input.next() {
        let flag = flag.to_str().ok_or("invalid argument")?;
        if args.is_empty() && info.contains(&flag) && input.next().is_none() {
            let help = matches!(flag, "-h" | "--help");
            return Ok(vec![if help { "--help" } else { "--version" }.into()]);
        }
        let (key, value) = match flag.strip_prefix("--session=") {
            Some(id) => ("--session", OsString::from(id)),
            None => (flag, input.next().ok_or("invalid argument")?),
        };
        let id = value.to_str().ok_or("invalid argument")?;
        let id = match key {
            "--session" => id.to_ascii_lowercase(),
            "--workspace" if id.as_bytes().get(14) == Some(&b'7') => id.into(),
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
