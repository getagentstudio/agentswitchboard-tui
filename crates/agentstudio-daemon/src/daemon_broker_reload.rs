//! A SIGHUP may confirm the running broker registration but cannot retarget it.
use crate::daemon_cli_config::{DaemonLaunch, DaemonLaunchMode, RouterBrokerDaemonConfig};

pub fn evaluate_broker_reload(
    current: &DaemonLaunch,
    current_broker: &RouterBrokerDaemonConfig,
    next: &DaemonLaunch,
) -> Result<(), &'static str> {
    let DaemonLaunchMode::RouterBroker(next_broker) = &next.mode else {
        return Err("the authority source changed");
    };
    if next.bind != current.bind
        || next.machine_id != current.machine_id
        || next.organization_id != current.organization_id
        || next_broker != current_broker
    {
        return Err("the broker target changed");
    }
    Ok(())
}

#[cfg(test)]
#[path = "daemon_broker_reload_test.rs"]
mod tests;
