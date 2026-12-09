use std::{ffi::OsString, path::PathBuf, sync::Arc};

use agentstudio_gateway::{
    fixture::fixture_session_source::{FixtureSessionSource, fixture_target},
    session::copy_cache::CopyLimits,
    unix_http::unix_gateway_server::GatewayServer,
};
use tokio::signal::unix::{SignalKind, signal};
use tokio_util::sync::CancellationToken;

const USAGE: &str = "Usage: agentstudio-gateway --fixture-socket <absolute socket path> \
[--recorded-turns | --oversized-fixture | --fixture-file <path>] \
[--copy-session-bytes N] [--copy-global-bytes N] [--unloaded-changes N] [--unloaded-change-bytes N]";

enum FixtureMode {
    Default,
    RecordedTurns,
    OversizedItem,
    FixtureFile(PathBuf),
}

struct LaunchOptions {
    socket: PathBuf,
    mode: FixtureMode,
    copy_limits: CopyLimits,
}

fn parse_launch(args: Vec<OsString>) -> Result<LaunchOptions, Box<dyn std::error::Error>> {
    let mut args = args.into_iter();
    let mut socket = None;
    let mut mode = FixtureMode::Default;
    let mut copy_limits = CopyLimits::CANDIDATE;
    let number = |value: Option<OsString>| -> Result<u64, Box<dyn std::error::Error>> {
        Ok(value
            .and_then(|value| value.into_string().ok())
            .ok_or(USAGE)?
            .parse::<u64>()?)
    };
    while let Some(flag) = args.next() {
        match flag.to_str().ok_or(USAGE)? {
            "--fixture-socket" => socket = Some(PathBuf::from(args.next().ok_or(USAGE)?)),
            "--recorded-turns" => mode = FixtureMode::RecordedTurns,
            "--oversized-fixture" => mode = FixtureMode::OversizedItem,
            "--fixture-file" => {
                mode = FixtureMode::FixtureFile(PathBuf::from(args.next().ok_or(USAGE)?));
            }
            "--copy-session-bytes" => copy_limits.session_bytes = number(args.next())?,
            "--copy-global-bytes" => copy_limits.global_bytes = number(args.next())?,
            "--unloaded-changes" => copy_limits.unloaded_changes = number(args.next())?,
            "--unloaded-change-bytes" => copy_limits.unloaded_change_bytes = number(args.next())?,
            _ => return Err(USAGE.into()),
        }
    }
    Ok(LaunchOptions {
        socket: socket.ok_or(USAGE)?,
        mode,
        copy_limits,
    })
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let launch = parse_launch(std::env::args_os().skip(1).collect())?;
    let mut publish = signal(SignalKind::user_defined1())?;
    let mut reset = signal(SignalKind::user_defined2())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let source = Arc::new(match launch.mode {
        FixtureMode::Default => FixtureSessionSource::default(),
        FixtureMode::RecordedTurns => FixtureSessionSource::recorded_turns()?,
        FixtureMode::OversizedItem => FixtureSessionSource::oversized_item()?,
        FixtureMode::FixtureFile(fixture_path) => {
            let contents = std::fs::read_to_string(fixture_path)?;
            FixtureSessionSource::from_recorded_turns_json(&contents)?
        }
    });
    let limits = launch.copy_limits;
    eprintln!(
        "gateway-copy-limits session_bytes={} global_bytes={} unloaded_changes={} unloaded_change_bytes={}",
        limits.session_bytes,
        limits.global_bytes,
        limits.unloaded_changes,
        limits.unloaded_change_bytes
    );
    let stop = CancellationToken::new();
    let server = GatewayServer::bind_with_copy_limits(
        &launch.socket,
        source.clone(),
        fixture_target(),
        limits,
    )
    .await?;
    let serving = server.serve(stop.clone());
    tokio::pin!(serving);

    let mut published = 0_u64;
    loop {
        tokio::select! {
            result = &mut serving => return result.map_err(Into::into),
            _ = terminate.recv() => break,
            _ = interrupt.recv() => break,
            _ = publish.recv() => {
                if !source.publish_next_scripted_batch()? {
                    published += 1;
                    source.append_notice(format!("Fixture live update {published}"))?;
                }
            }
            _ = reset.recv() => source.reset_epoch()?,
        }
    }
    stop.cancel();
    serving.await?;
    Ok(())
}
