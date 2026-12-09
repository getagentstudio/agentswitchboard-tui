use std::{path::PathBuf, sync::Arc};

use agentstudio_gateway::{
    fixture::fixture_session_source::{FixtureSessionSource, fixture_target},
    unix_http::unix_gateway_server::GatewayServer,
};
use tokio::signal::unix::{SignalKind, signal};
use tokio_util::sync::CancellationToken;

enum FixtureMode {
    Default,
    RecordedTurns,
    OversizedItem,
    FixtureFile(PathBuf),
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let (path, mode) = match args.as_slice() {
        [option, path] if option == "--fixture-socket" => {
            (PathBuf::from(path), FixtureMode::Default)
        }
        [option, path, flag] if option == "--fixture-socket" && flag == "--recorded-turns" => {
            (PathBuf::from(path), FixtureMode::RecordedTurns)
        }
        [option, path, flag] if option == "--fixture-socket" && flag == "--oversized-fixture" => {
            (PathBuf::from(path), FixtureMode::OversizedItem)
        }
        [option, path, flag, fixture_path]
            if option == "--fixture-socket" && flag == "--fixture-file" =>
        {
            (
                PathBuf::from(path),
                FixtureMode::FixtureFile(PathBuf::from(fixture_path)),
            )
        }
        _ => {
            return Err(
                "Usage: agentstudio-gateway --fixture-socket <absolute socket path> [--recorded-turns | --oversized-fixture | --fixture-file <path>]"
                    .into(),
            );
        }
    };
    let mut publish = signal(SignalKind::user_defined1())?;
    let mut reset = signal(SignalKind::user_defined2())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let source = Arc::new(match mode {
        FixtureMode::Default => FixtureSessionSource::default(),
        FixtureMode::RecordedTurns => FixtureSessionSource::recorded_turns()?,
        FixtureMode::OversizedItem => FixtureSessionSource::oversized_item()?,
        FixtureMode::FixtureFile(fixture_path) => {
            let contents = std::fs::read_to_string(fixture_path)?;
            FixtureSessionSource::from_recorded_turns_json(&contents)?
        }
    });
    let stop = CancellationToken::new();
    let server = GatewayServer::bind(&path, source.clone(), fixture_target()).await?;
    let serving = server.serve(stop.clone());
    tokio::pin!(serving);

    let mut published = 0_u64;
    loop {
        tokio::select! {
            result = &mut serving => return result.map_err(Into::into),
            _ = terminate.recv() => break,
            _ = interrupt.recv() => break,
            _ = publish.recv() => {
                published += 1;
                source.append_notice(format!("Fixture live update {published}"))?;
            }
            _ = reset.recv() => source.reset_epoch()?,
        }
    }
    stop.cancel();
    serving.await?;
    Ok(())
}
