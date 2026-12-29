use std::{ffi::OsString, path::PathBuf, sync::Arc};

#[cfg(feature = "fixture-gateway")]
use agentstudio_gateway::{
    approvals::fixture_approval_source::FixtureApprovalSource,
    fixture::{
        fixture_session_source::{FixtureSessionSource, fixture_target},
        fixture_workspace_ext::FixtureWorkspaceExt,
    },
    session::page_service::ReadLimits,
    unix_http::unix_gateway_server::GatewayServer,
};
use agentstudio_gateway::{
    desktop_diagnostics::StderrDiagnosticSink,
    desktop_lifecycle::UnixSignalLifecycle,
    gateway_auto_launch::{parse_auto_arguments, run_auto_launch},
    remote_link_launch::run_remote_link,
};
use agentstudio_link_quiche::SystemLinkClock;
use agentstudio_router_broker::peer_transport::MacOsPeerAuthenticator;
#[cfg(feature = "fixture-gateway")]
use tokio::signal::unix::{SignalKind, signal};
#[cfg(feature = "fixture-gateway")]
use tokio_util::sync::CancellationToken;

#[cfg(feature = "fixture-gateway")]
const USAGE: &str = "Usage: agentstudio-gateway --fixture-socket <absolute socket path> \
[--recorded-turns | --oversized-fixture | --fixture-file <path>] \
[--copy-session-bytes N] [--copy-global-bytes N] [--unloaded-changes N] [--unloaded-change-bytes N] \
[--page-bytes N] [--endpoint-scope] [--approvals-fixture] [--daily-use-fixture] [--daily-use-spoof-approval] [--tool-requests-fixture]";

#[cfg(feature = "fixture-gateway")]
enum FixtureMode {
    Default,
    RecordedTurns,
    OversizedItem,
    FixtureFile(PathBuf),
}

#[cfg(feature = "fixture-gateway")]
struct LaunchOptions {
    socket: PathBuf,
    mode: FixtureMode,
    read_limits: ReadLimits,
    /// Serve every session of the fixture endpoint (M11), not only the fixture session.
    endpoint_scope: bool,
    /// Seed two approvals and a question on the fixture session (R51 checks).
    approvals_fixture: bool,
    daily_use: bool,
    spoof_approval: bool,
    tool_requests: bool,
}

#[cfg(feature = "fixture-gateway")]
fn parse_launch(args: Vec<OsString>) -> Result<LaunchOptions, Box<dyn std::error::Error>> {
    let mut args = args.into_iter();
    let mut socket = None;
    let mut mode = FixtureMode::Default;
    let mut read_limits = ReadLimits::CANDIDATE;
    let mut endpoint_scope = false;
    let mut approvals_fixture = false;
    let mut daily_use = false;
    let mut spoof_approval = false;
    let mut tool_requests = false;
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
            "--copy-session-bytes" => read_limits.copy.session_bytes = number(args.next())?,
            "--copy-global-bytes" => read_limits.copy.global_bytes = number(args.next())?,
            "--unloaded-changes" => read_limits.copy.unloaded_changes = number(args.next())?,
            "--unloaded-change-bytes" => {
                read_limits.copy.unloaded_change_bytes = number(args.next())?;
            }
            // Lowers (never raises) the most item bytes one page assembles.
            "--page-bytes" => read_limits.page_bytes = number(args.next())?,
            "--endpoint-scope" => endpoint_scope = true,
            "--daily-use-fixture" => daily_use = true,
            "--daily-use-spoof-approval" => spoof_approval = true,
            "--tool-requests-fixture" => tool_requests = true,
            "--approvals-fixture" => approvals_fixture = true,
            _ => return Err(USAGE.into()),
        }
    }
    Ok(LaunchOptions {
        socket: socket.ok_or(USAGE)?,
        mode,
        read_limits,
        endpoint_scope,
        approvals_fixture,
        daily_use,
        spoof_approval,
        tool_requests,
    })
}

#[cfg(feature = "fixture-gateway")]
struct FixtureSessionList(FixtureWorkspaceExt);

#[cfg(feature = "fixture-gateway")]
impl agentstudio_gateway::remote::central_session_list::CentralSessionListSource
    for FixtureSessionList
{
    fn list<'a>(
        &'a self,
        filter: Option<&'a agentstudio_gateway_contract::session_list_wire::TitleFilter>,
        cancellation: CancellationToken,
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<
            agentstudio_gateway_contract::session_list_wire::SessionListReply,
            agentstudio_gateway::remote::central_session_list::CentralListError,
        >,
    > {
        Box::pin(async move {
            if cancellation.is_cancelled() {
                return Err(
                    agentstudio_gateway::remote::central_session_list::CentralListError::Cancelled,
                );
            }
            Ok(self.0.list_sessions(filter))
        })
    }
}

fn main() -> std::process::ExitCode {
    match launch_gateway() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("gateway-refused reason={error}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn launch_gateway() -> Result<(), Box<dyn std::error::Error>> {
    use rustix::process::{Resource, Rlimit, setrlimit, umask};
    setrlimit(
        Resource::Core,
        Rlimit {
            current: Some(0),
            maximum: Some(0),
        },
    )?;
    #[cfg(target_os = "linux")]
    rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)?;
    umask(rustix::fs::Mode::from_raw_mode(0o077));
    #[cfg(all(feature = "staged-peer-pin", not(feature = "staged-authority")))]
    let features = "staged-peer-pin";
    #[cfg(not(feature = "staged-peer-pin"))]
    let features = "none";
    #[cfg(all(feature = "staged-authority", not(feature = "staged-bearer-file")))]
    let features = "staged-authority";
    #[cfg(feature = "staged-bearer-file")]
    let features = "staged-authority,staged-bearer-file";
    eprintln!("gateway-build staged={features}");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    run_with_background_shutdown(runtime, serve_gateway())
}

fn run_with_background_shutdown<F, T>(runtime: tokio::runtime::Runtime, future: F) -> T
where
    F: std::future::Future<Output = T>,
{
    let outcome = runtime.block_on(future);
    // A cancelled DNS lookup can still have a worker blocked in the OS resolver.
    runtime.shutdown_background();
    outcome
}

async fn serve_gateway() -> Result<(), Box<dyn std::error::Error>> {
    let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    if arguments
        .iter()
        .any(|argument| argument == "--fixture-socket")
    {
        #[cfg(feature = "fixture-gateway")]
        return run_fixture(arguments).await;
        #[cfg(not(feature = "fixture-gateway"))]
        return Err("fixture-socket requires a fixture-gateway build".into());
    }
    let broker_authenticator = Arc::new(MacOsPeerAuthenticator::for_local_client());
    // `--remote-link <config>`: the gateway in front of a daemon on another Mac.
    if let [flag, config] = arguments.as_slice()
        && flag == "--remote-link"
    {
        // Installed first, so a SIGHUP while starting never ends the process.
        let signals = UnixSignalLifecycle::install()?;
        return run_remote_link(&PathBuf::from(config), broker_authenticator, signals).await;
    }
    let auto = parse_auto_arguments(arguments)?;
    let signals = UnixSignalLifecycle::install()?;
    // The process's one clock, made here and passed down.
    let clock = Arc::new(SystemLinkClock::starting_now());
    let diagnostics = Arc::new(StderrDiagnosticSink);
    run_auto_launch(auto, clock, broker_authenticator, signals, diagnostics).await
}

#[cfg(feature = "fixture-gateway")]
async fn run_fixture(arguments: Vec<OsString>) -> Result<(), Box<dyn std::error::Error>> {
    let launch = parse_launch(arguments)?;
    let mut publish = signal(SignalKind::user_defined1())?;
    let mut reset = signal(SignalKind::user_defined2())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let clock = agentstudio_gateway::desktop_clock::process_clock();
    let source = Arc::new(match launch.mode {
        FixtureMode::Default => FixtureSessionSource::default(),
        FixtureMode::RecordedTurns => FixtureSessionSource::recorded_turns()?,
        FixtureMode::OversizedItem => FixtureSessionSource::oversized_item()?,
        FixtureMode::FixtureFile(fixture_path) => {
            let contents = std::fs::read_to_string(fixture_path)?;
            // The one clock this process holds scripted reads against.
            FixtureSessionSource::from_recorded_turns_json(&contents, clock.clone())?
        }
    });
    let limits = launch.read_limits;
    eprintln!(
        "gateway-copy-limits session_bytes={} global_bytes={} unloaded_changes={} unloaded_change_bytes={} page_bytes={}",
        limits.copy.session_bytes,
        limits.copy.global_bytes,
        limits.copy.unloaded_changes,
        limits.copy.unloaded_change_bytes,
        limits.page_bytes
    );
    let stop = CancellationToken::new();
    let server = if launch.endpoint_scope {
        GatewayServer::bind_for_endpoint_with_read_limits(
            &launch.socket,
            source.clone(),
            source.listed_target().endpoint,
            limits,
        )
        .await?
    } else {
        GatewayServer::bind_with_read_limits(
            &launch.socket,
            source.clone(),
            source.listed_target(),
            limits,
        )
        .await?
    };
    // Central's approvals are stood in for by the fixture's own (R51).
    let approvals = if launch.tool_requests {
        FixtureApprovalSource::tool_requests(fixture_target())?
    } else if launch.spoof_approval {
        FixtureApprovalSource::daily_spoof(fixture_target())?
    } else if launch.approvals_fixture {
        let primary = FixtureApprovalSource::seeded(fixture_target())?;
        if launch.endpoint_scope || launch.daily_use {
            let mut secondary = fixture_target();
            secondary.session_id = "ses_fixture_second".to_owned();
            primary.with_secondary_request(secondary)?
        } else {
            primary
        }
    } else {
        source.scripted_approvals()
    };
    let changes = source.clone();
    let approvals = approvals.with_changes(Arc::new(move |target| {
        if let Err(error) = changes.approvals_changed(target) {
            eprintln!("fixture approval hint failed: {error}");
        }
    }));
    let server = server.with_fixture_peer().with_approval_source(approvals);
    let server = if launch.daily_use {
        let workspace = FixtureWorkspaceExt::new(source.clone(), clock.clone())?;
        server
            .with_central_session_list(FixtureSessionList(workspace.clone()))
            .with_workspace_ext_source(workspace)
    } else {
        server
    };
    let serving = server.with_clock(clock).serve(stop.clone());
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

#[cfg(test)]
#[path = "main_test.rs"]
mod tests;
