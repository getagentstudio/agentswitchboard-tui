//! `agentstudio-gateway` with no config: it asks the Router on this Mac who the Mac is
//! enrolled as, and serves every endpoint of this Mac through the Router's broker.
//!
//! Everything the Router's answer decides is checked before the socket's directory is made
//! or anything is dialed: Central's Person-Link must be named, and must be the enrolled
//! organization's.
use crate::{
    desktop_lifecycle::{ConfigSource, LaunchReadError, LifecycleEvent, LifecycleSignal},
    peer_auth::GatewayPeerAuth,
    remote::{
        person_link_settings::{PersonLinkSettingError, PersonLinkUrl},
        remote_cli_config::{GatewayLinkMode, RemoteLinkLaunch, RouterBrokerGatewayConfig},
    },
    remote_broker_launch::router_socket_paths,
    remote_link_launch::serve_remote_link,
    session::gateway_scope::{GatewayScope, SessionRoutes},
    unix_http::create_private_directories,
};
use agentstudio_gateway_contract::session_contract::EndpointRef;
use agentstudio_gateway_core::ports::diagnostic_sink::DiagnosticSink;
use agentstudio_link_quiche::LinkClock;
use agentstudio_router_broker::{
    enrollment_discovery::{
        EnrollmentDiscoveryError, LocalEnrollment, await_local_enrollment,
        describe_local_enrollment,
    },
    peer_transport::{BrokerEndpoint, LocalPeerAuthenticator},
};
use std::{collections::BTreeSet, error::Error, ffi::OsString, path::PathBuf, sync::Arc};
use workspace_capability_ticket::MachineId;
use workspace_ids::WorkspaceId;

#[cfg(debug_assertions)]
const USAGE: &str = "Usage: agentstudio-gateway [--auto] [--socket <absolute path>] [--workspace <UUIDv7>]... [--router-root <absolute path>] | --remote-link <absolute config path>";
#[cfg(not(debug_assertions))]
const USAGE: &str = "Usage: agentstudio-gateway [--auto] [--socket <absolute path>] [--workspace <UUIDv7>]... | --remote-link <absolute config path>";

/// The default socket's directories under the person's home, then the socket.
const DEFAULT_SOCKET_DIRECTORIES: [&str; 2] = [".agentstudio", "tui"];
const DEFAULT_SOCKET_NAME: &str = "gateway.sock";

/// What an automatic launch may choose for itself. Everything else is the Router's answer.
#[derive(Debug, Eq, PartialEq)]
pub struct GatewayAutoLaunch {
    /// Absent, the default socket under the person's home.
    socket: Option<PathBuf>,
    /// Absent, every workspace the person may read on this Mac.
    workspace_ids: Option<Vec<WorkspaceId>>,
    peer_auth: GatewayPeerAuth,
    #[cfg(debug_assertions)]
    router_root: Option<PathBuf>,
}

/// Why the gateway could not learn what to serve.
#[derive(Debug, thiserror::Error)]
pub enum GatewayAutoLaunchError {
    #[error("{USAGE}")]
    Usage,
    #[error("{flag} must be absolute")]
    PathNotAbsolute { flag: &'static str },
    #[error("--workspace must be a UUIDv7")]
    WorkspaceNotId,
    #[error(transparent)]
    Discovery(#[from] EnrollmentDiscoveryError),
    #[error("the Router named no Person-Link URL for this Mac's enrollment")]
    PersonLinkUrlMissing,
    #[error("the Router's Person-Link URL was refused: {0}")]
    PersonLinkUrl(#[from] PersonLinkSettingError),
    #[error("the Router's Person-Link URL is another organization's")]
    PersonLinkOrganization,
    #[error("the Router described an enrollment no gateway can serve")]
    EnrollmentNotServable,
}

/// Reads the command line. Nothing is opened or dialed here.
pub fn parse_auto_arguments(
    arguments: Vec<OsString>,
) -> Result<GatewayAutoLaunch, GatewayAutoLaunchError> {
    use GatewayAutoLaunchError::{PathNotAbsolute, Usage, WorkspaceNotId};
    let mut arguments = arguments.into_iter();
    let mut auto = false;
    let mut launch = GatewayAutoLaunch {
        socket: None,
        workspace_ids: None,
        peer_auth: GatewayPeerAuth::LauncherOnly,
        #[cfg(debug_assertions)]
        router_root: None,
    };
    let absolute = |path: Option<OsString>, flag| {
        let path = PathBuf::from(path.ok_or(Usage)?);
        path.is_absolute()
            .then_some(path)
            .ok_or(PathNotAbsolute { flag })
    };
    while let Some(flag) = arguments.next() {
        match flag.to_str() {
            Some("--auto") if !auto => auto = true,
            Some("--socket") if launch.socket.is_none() => {
                launch.socket = Some(absolute(arguments.next(), "--socket")?);
            }
            Some("--workspace") => {
                let text = arguments.next().ok_or(Usage)?;
                let id = text.to_str().and_then(|text| text.parse().ok());
                launch
                    .workspace_ids
                    .get_or_insert_default()
                    .push(id.ok_or(WorkspaceNotId)?);
            }
            #[cfg(debug_assertions)]
            Some("--router-root") if launch.router_root.is_none() => {
                launch.router_root = Some(absolute(arguments.next(), "--router-root")?);
            }
            #[cfg(feature = "staged-authority")]
            Some("--staged-uid-only") if launch.peer_auth == GatewayPeerAuth::LauncherOnly => {
                launch.peer_auth = GatewayPeerAuth::FixtureUidOnly;
            }
            _ => return Err(Usage),
        }
    }
    Ok(launch)
}

/// Runs the gateway for this Mac's enrollment until `signals` stops it. The caller supplies
/// the process's one clock, how a broker peer is trusted and where link events are told.
pub async fn run_auto_launch(
    auto: GatewayAutoLaunch,
    clock: Arc<dyn LinkClock>,
    broker_authenticator: Arc<dyn LocalPeerAuthenticator>,
    mut signals: impl LifecycleSignal,
    diagnostics: Arc<dyn DiagnosticSink>,
) -> Result<(), Box<dyn Error>> {
    let sockets = router_socket_paths(
        #[cfg(debug_assertions)]
        auto.router_root.as_deref(),
    )?;
    let broker = BrokerEndpoint {
        path: sockets.broker,
        authenticator: broker_authenticator.clone(),
    };
    let (socket, home) = match &auto.socket {
        Some(socket) => (socket.clone(), None),
        None => {
            let home = local_peer_auth::current_user_home()?;
            let directory = DEFAULT_SOCKET_DIRECTORIES
                .iter()
                .fold(home.clone(), |path, name| path.join(name));
            (directory.join(DEFAULT_SOCKET_NAME), Some(home))
        }
    };
    let enrollment = tokio::select! {
        enrollment = await_local_enrollment(&broker, clock.as_ref()) => enrollment?,
        () = stop_requested(&mut signals) => return Ok(()),
    };
    let launch = auto.launch_for(&enrollment, socket.clone())?;
    if let Some(home) = home {
        create_private_directories(&home, &DEFAULT_SOCKET_DIRECTORIES)?;
    }
    let config = EnrollmentConfigSource {
        auto,
        socket,
        broker,
        clock: clock.clone(),
    };
    serve_remote_link(
        launch,
        clock,
        broker_authenticator,
        config,
        signals,
        diagnostics,
    )
    .await
}

/// A reload has nothing to compare while the gateway is still starting, so it is passed over.
async fn stop_requested(signals: &mut impl LifecycleSignal) {
    while !matches!(signals.next().await, LifecycleEvent::Stop) {}
}

impl GatewayAutoLaunch {
    fn broker_of(&self, person_id: uuid::Uuid) -> RouterBrokerGatewayConfig {
        RouterBrokerGatewayConfig {
            person_id,
            #[cfg(debug_assertions)]
            router_root: self.router_root.clone(),
        }
    }

    /// The launch settings the enrollment decides.
    fn launch_for(
        &self,
        enrollment: &LocalEnrollment,
        socket: PathBuf,
    ) -> Result<RemoteLinkLaunch, GatewayAutoLaunchError> {
        let url = enrollment
            .person_link_url
            .as_deref()
            .ok_or(GatewayAutoLaunchError::PersonLinkUrlMissing)?;
        let url = PersonLinkUrl::parse(url)?;
        if url.organization().as_str() != enrollment.organization_id.to_string() {
            return Err(GatewayAutoLaunchError::PersonLinkOrganization);
        }
        let service_id = enrollment.service_id.to_string();
        let endpoints: BTreeSet<String> = enrollment.endpoint_ids.iter().cloned().collect();
        let endpoint = EndpointRef {
            service_id: service_id.clone(),
            endpoint_id: endpoints
                .first()
                .cloned()
                .ok_or(GatewayAutoLaunchError::EnrollmentNotServable)?,
        };
        let scope = GatewayScope::machine(service_id, endpoints)
            .map_err(|_| GatewayAutoLaunchError::EnrollmentNotServable)?;
        Ok(RemoteLinkLaunch {
            socket,
            endpoint,
            routes: SessionRoutes {
                scope,
                #[cfg(feature = "staged-authority")]
                session_endpoints: Default::default(),
            },
            peer_auth: self.peer_auth.clone(),
            machine_id: MachineId::from_bytes(*enrollment.machine_id.as_bytes())
                .map_err(|_| GatewayAutoLaunchError::EnrollmentNotServable)?,
            mode: GatewayLinkMode::RouterBroker {
                broker: self.broker_of(enrollment.person_id),
                url,
                workspace_ids: self.workspace_ids.clone(),
            },
            central_session_list: None,
            sessions: Default::default(),
            utc_origin_unix_ms: None,
        })
    }
}

/// Asks the Router again, so a reload sees whether the enrollment is still the one served.
struct EnrollmentConfigSource {
    auto: GatewayAutoLaunch,
    socket: PathBuf,
    broker: BrokerEndpoint,
    clock: Arc<dyn LinkClock>,
}
impl ConfigSource for EnrollmentConfigSource {
    async fn read(&self) -> Result<RemoteLinkLaunch, LaunchReadError> {
        let refused = |error: GatewayAutoLaunchError| LaunchReadError::Enrollment(error.into());
        let enrollment = describe_local_enrollment(&self.broker, self.clock.as_ref())
            .await
            .map_err(|error| refused(error.into()))?;
        self.auto
            .launch_for(&enrollment, self.socket.clone())
            .map_err(refused)
    }
}

#[cfg(test)]
#[path = "gateway_auto_launch_test.rs"]
mod tests;
