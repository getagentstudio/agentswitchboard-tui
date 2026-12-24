//! Asks the Router on this Mac who it is enrolled as, so a daemon or gateway needs no
//! hand-written ids. The reply is checked here, where it enters.
use crate::{
    broker_wire::{
        BrokerOpeningRequest, FeedRefusal, LocalEnrollmentReply, read_control, write_control,
    },
    is_v7,
    peer_transport::BrokerEndpoint,
};
use agentstudio_gateway_contract::session_contract::{EndpointRef, SessionRef};
use agentstudio_link_core::LinkClock;
use std::{collections::BTreeSet, io, time::Duration};
use uuid::Uuid;

const DESCRIBE_LIMIT: Duration = Duration::from_secs(5);
/// Waits between startup attempts while the Router is still binding its socket.
const STARTUP_RETRY_WAITS: [Duration; 4] = [
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
];

/// A checked enrollment: every id is a UUIDv7 and every endpoint can name a session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LocalEnrollment {
    pub machine_id: Uuid,
    pub organization_id: Uuid,
    pub person_id: Uuid,
    pub service_id: Uuid,
    pub endpoint_ids: Vec<String>,
    pub person_link_url: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum EnrollmentDiscoveryError {
    #[error("the Router broker could not be reached: {0}")]
    Connect(#[source] io::Error),
    #[error("the Router broker did not describe this Mac's enrollment: {0}")]
    Exchange(#[source] io::Error),
    #[error("the Router broker did not answer in time")]
    TimedOut,
    // Debug escapes any control character the detail carries.
    #[error("the Router refused to describe this Mac's enrollment ({reason:?}): {detail:?}")]
    Refused { reason: FeedRefusal, detail: String },
    #[error("the Router described a {field} that is not a UUIDv7")]
    NotUuidV7 { field: &'static str },
    #[error("the Router described no endpoints")]
    NoEndpoints,
    #[error("the Router described an endpoint no session can name")]
    InvalidEndpoint,
    #[error("the Router described one endpoint twice")]
    RepeatedEndpoint,
}

impl EnrollmentDiscoveryError {
    /// The Router has not bound its socket yet, or left a dead one behind.
    fn is_router_starting(&self) -> bool {
        matches!(
            self,
            Self::Connect(error)
                if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused)
        )
    }
}

/// One question to the Router's `broker.sock`, answered within five seconds.
pub async fn describe_local_enrollment(
    endpoint: &BrokerEndpoint,
    clock: &dyn LinkClock,
) -> Result<LocalEnrollment, EnrollmentDiscoveryError> {
    let exchange = async {
        let mut socket = endpoint
            .connect()
            .await
            .map_err(EnrollmentDiscoveryError::Connect)?;
        let request = BrokerOpeningRequest::DescribeLocalEnrollment {
            protocol_version: 1,
        };
        write_control(&mut socket, &request)
            .await
            .map_err(EnrollmentDiscoveryError::Exchange)?;
        read_control(&mut socket)
            .await
            .map_err(EnrollmentDiscoveryError::Exchange)
    };
    let reply = tokio::select! {
        biased;
        () = clock.sleep_until(clock.now().after(DESCRIBE_LIMIT)) => {
            return Err(EnrollmentDiscoveryError::TimedOut);
        }
        reply = exchange => reply?,
    };
    checked_enrollment(reply)
}

/// As `describe_local_enrollment`, but rides out a Router that is still starting. Every
/// other failure ends at once.
pub async fn await_local_enrollment(
    endpoint: &BrokerEndpoint,
    clock: &dyn LinkClock,
) -> Result<LocalEnrollment, EnrollmentDiscoveryError> {
    for wait in STARTUP_RETRY_WAITS {
        match describe_local_enrollment(endpoint, clock).await {
            Err(error) if error.is_router_starting() => {
                clock.sleep_until(clock.now().after(wait)).await;
            }
            outcome => return outcome,
        }
    }
    describe_local_enrollment(endpoint, clock).await
}

fn checked_enrollment(
    reply: LocalEnrollmentReply,
) -> Result<LocalEnrollment, EnrollmentDiscoveryError> {
    let enrollment = match reply {
        LocalEnrollmentReply::Refused { reason, detail } => {
            return Err(EnrollmentDiscoveryError::Refused { reason, detail });
        }
        LocalEnrollmentReply::Described {
            machine_id,
            organization_id,
            person_id,
            service_id,
            endpoint_ids,
            person_link_url,
        } => LocalEnrollment {
            machine_id,
            organization_id,
            person_id,
            service_id,
            endpoint_ids,
            person_link_url,
        },
    };
    for (field, id) in [
        ("machine id", enrollment.machine_id),
        ("organization id", enrollment.organization_id),
        ("person id", enrollment.person_id),
        ("service id", enrollment.service_id),
    ] {
        if !is_v7(id) {
            return Err(EnrollmentDiscoveryError::NotUuidV7 { field });
        }
    }
    if enrollment.endpoint_ids.is_empty() {
        return Err(EnrollmentDiscoveryError::NoEndpoints);
    }
    let mut seen = BTreeSet::new();
    for endpoint_id in &enrollment.endpoint_ids {
        // The contract owns what an endpoint id may be.
        let session = SessionRef {
            endpoint: EndpointRef {
                service_id: enrollment.service_id.to_string(),
                endpoint_id: endpoint_id.clone(),
            },
            session_id: "s".to_owned(),
        };
        if !session.is_valid() {
            return Err(EnrollmentDiscoveryError::InvalidEndpoint);
        }
        if !seen.insert(endpoint_id) {
            return Err(EnrollmentDiscoveryError::RepeatedEndpoint);
        }
    }
    Ok(enrollment)
}

#[cfg(test)]
#[path = "enrollment_discovery_test.rs"]
mod tests;
