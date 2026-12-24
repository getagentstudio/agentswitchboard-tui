//! How the daemon is told what to serve: a config file (`--config`), or nothing at all, when
//! it asks the Router on this Mac who the Mac is enrolled as.
//!
//! An automatic launch always binds loopback (SEC-06) and always registers through the
//! Router's broker, whatever the build's features.
use crate::daemon_cli_config::{
    DaemonConfigError, DaemonLaunch, DaemonLaunchMode, RouterBrokerDaemonConfig, read_daemon_config,
};
use agentstudio_link_core::LinkClock;
use agentstudio_router_broker::{
    enrollment_discovery::{
        EnrollmentDiscoveryError, LocalEnrollment, await_local_enrollment,
        describe_local_enrollment,
    },
    peer_transport::BrokerEndpoint,
};
use std::{
    ffi::OsString,
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
};
use workspace_capability_ticket::{MachineId, OrganizationId};

#[cfg(debug_assertions)]
const USAGE: &str = "Usage: agentstudio-daemon [--auto] [--bind <loopback address:port>] [--router-root <absolute path>] | --config <absolute path to JSON>";
#[cfg(not(debug_assertions))]
const USAGE: &str = "Usage: agentstudio-daemon [--auto] [--bind <loopback address:port>] | --config <absolute path to JSON>";

/// Where the launch settings come from, for the process's whole life.
#[derive(Debug)]
pub enum DaemonLaunchSource {
    ConfigFile(PathBuf),
    LocalEnrollment(AutoLaunchOptions),
}

/// What an automatic launch may choose for itself. Everything else is the Router's answer.
#[derive(Debug, Eq, PartialEq)]
pub struct AutoLaunchOptions {
    bind: SocketAddr,
    broker: RouterBrokerDaemonConfig,
}

/// Why the daemon could not learn what to serve.
#[derive(Debug, thiserror::Error)]
pub enum DaemonLaunchError {
    #[error("{USAGE}")]
    Usage,
    #[error(transparent)]
    Config(#[from] DaemonConfigError),
    #[error(transparent)]
    Discovery(#[from] EnrollmentDiscoveryError),
}

/// Reads the command line. Nothing is opened or dialed here.
pub fn parse_daemon_arguments(
    arguments: Vec<OsString>,
) -> Result<DaemonLaunchSource, DaemonLaunchError> {
    let mut arguments = arguments.into_iter();
    let mut auto = false;
    let mut bind = None;
    #[cfg(debug_assertions)]
    let mut router_root = None;
    let mut options_seen = false;
    while let Some(flag) = arguments.next() {
        match flag.to_str() {
            Some("--config") if !options_seen => {
                return match (arguments.next(), arguments.next()) {
                    (Some(path), None) => Ok(DaemonLaunchSource::ConfigFile(path.into())),
                    _ => Err(DaemonLaunchError::Usage),
                };
            }
            Some("--auto") if !auto => auto = true,
            Some("--bind") if bind.is_none() => {
                let address = arguments
                    .next()
                    .and_then(|text| text.to_str()?.parse::<SocketAddr>().ok());
                bind = Some(address.ok_or(DaemonLaunchError::Usage)?);
            }
            #[cfg(debug_assertions)]
            Some("--router-root") if router_root.is_none() => {
                let root = arguments.next().ok_or(DaemonLaunchError::Usage)?;
                router_root = Some(PathBuf::from(root));
            }
            _ => return Err(DaemonLaunchError::Usage),
        }
        options_seen = true;
    }
    let broker = RouterBrokerDaemonConfig {
        #[cfg(debug_assertions)]
        router_root,
    };
    let bind = bind.unwrap_or_else(|| (Ipv4Addr::LOCALHOST, 0).into());
    Ok(DaemonLaunchSource::LocalEnrollment(AutoLaunchOptions::new(
        bind, broker,
    )?))
}

impl AutoLaunchOptions {
    /// Refuses a bind address another Mac could reach, in every build.
    pub fn new(
        bind: SocketAddr,
        broker: RouterBrokerDaemonConfig,
    ) -> Result<Self, DaemonConfigError> {
        if !bind.ip().is_loopback() {
            return Err(DaemonConfigError::NonLoopbackBindRefused);
        }
        #[cfg(debug_assertions)]
        if broker
            .router_root
            .as_ref()
            .is_some_and(|root| !root.is_absolute())
        {
            return Err(DaemonConfigError::PathNotAbsolute {
                field: "--router-root",
            });
        }
        Ok(Self { bind, broker })
    }

    pub fn broker(&self) -> &RouterBrokerDaemonConfig {
        &self.broker
    }

    /// The launch settings for the enrollment the Router at `endpoint` describes, waiting
    /// out a Router that is still starting.
    pub async fn discover_launch(
        &self,
        endpoint: &BrokerEndpoint,
        clock: &dyn LinkClock,
    ) -> Result<DaemonLaunch, DaemonLaunchError> {
        self.launch_for(&await_local_enrollment(endpoint, clock).await?)
    }

    /// Asks once more, for a reload: a Router that is not there leaves the daemon as it is.
    pub async fn rediscover_launch(
        &self,
        endpoint: &BrokerEndpoint,
        clock: &dyn LinkClock,
    ) -> Result<DaemonLaunch, DaemonLaunchError> {
        self.launch_for(&describe_local_enrollment(endpoint, clock).await?)
    }

    fn launch_for(&self, enrollment: &LocalEnrollment) -> Result<DaemonLaunch, DaemonLaunchError> {
        let not_v7 = |field| DaemonConfigError::NotUuidV7 { field };
        Ok(DaemonLaunch {
            bind: self.bind,
            mode: DaemonLaunchMode::RouterBroker(self.broker.clone()),
            machine_id: MachineId::from_bytes(*enrollment.machine_id.as_bytes())
                .map_err(|_| not_v7("machine_id"))?,
            organization_id: OrganizationId::from_bytes(*enrollment.organization_id.as_bytes())
                .map_err(|_| not_v7("organization_id"))?,
            utc_origin_unix_ms: None,
        })
    }
}

impl DaemonLaunchSource {
    /// The settings as they stand now, for a daemon already serving through `endpoint`.
    pub async fn read_again(
        &self,
        endpoint: &BrokerEndpoint,
        clock: &dyn LinkClock,
    ) -> Result<DaemonLaunch, DaemonLaunchError> {
        match self {
            Self::ConfigFile(path) => Ok(read_daemon_config(path)?),
            Self::LocalEnrollment(options) => options.rediscover_launch(endpoint, clock).await,
        }
    }
}

#[cfg(test)]
#[path = "daemon_auto_launch_test.rs"]
mod tests;
