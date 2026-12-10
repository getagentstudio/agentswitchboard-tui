//! The `agentstudio-gateway --remote-link` launch config (gw/DEL-02 CLI wiring): one JSON
//! file naming the gateway's socket, the far Mac's endpoint, the daemon's directory record
//! as Central introduced it, the workspace ticket, Central's session list and the sessions
//! this gateway may read.
//!
//! Staged stand-in: the record, the ticket and the session table are given in this file, and
//! the ticket is read again on `SIGHUP`, until Central's introduction feed and ticket refresh
//! reach the gateway live. The ticket is a credential: nothing here prints it.
//!
//! Untrusted text is parsed here, where it enters: unknown fields are refused, the socket
//! path must be absolute, every id must be a UUIDv7, and the record must be a well-formed
//! ML-DSA-65 daemon identity.

use std::collections::BTreeMap;
use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use agentstudio_gateway_contract::session_contract::{EndpointRef, SessionRef};
use agentstudio_link_core::{
    MalformedPeerIdentity, PeerIdentity, PeerIdentityAlgorithm, PeerIdentityRecord,
};
use agentstudio_link_wire::{SessionRef as LinkSessionRef, WorkspaceTicketBytes};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use uuid::{Uuid, Variant};
use workspace_capability_ticket::MachineId;

use super::link_session_addresses::FixedLinkSessions;

/// The config file as written.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteLinkConfig {
    /// The gateway's Unix socket, in an owner-private (0700) directory.
    pub socket: PathBuf,
    /// The far Mac's endpoint: every target this gateway serves names it.
    pub endpoint: RemoteEndpointConfig,
    /// The machine whose directory record the gateway dials.
    pub machine_id: Uuid,
    /// The daemon's directory record, as Central introduced it.
    pub peer: PeerRecordConfig,
    /// Central's signed workspace ticket, as Central issued it.
    pub workspace_ticket: WorkspaceTicketText,
    /// Central's session list (`GET /v1/sessions`); absent, `session_list` is out of scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub central_session_list: Option<SocketAddr>,
    /// Session id to the attachment generation the daemon's read address names. A session
    /// not listed is denied without a read.
    pub sessions: BTreeMap<String, u64>,
    /// The UTC reading, in Unix milliseconds, the process's one clock starts at. Absent, the
    /// clock reads the system clock once at launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utc_origin_unix_ms: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteEndpointConfig {
    pub service_id: String,
    pub endpoint_id: String,
}

/// `PeerIdentityRecord` as written; the algorithm is ML-DSA-65, the only one introduced.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PeerRecordConfig {
    /// The UDP address to dial.
    pub address: SocketAddr,
    /// The daemon's raw 1,952-byte ML-DSA-65 public key, standard base64.
    pub public_key_base64: String,
    pub identity_key_id: Uuid,
    pub generation: u64,
    pub machine_id: Uuid,
    pub organization_id: Uuid,
    pub not_after_unix_ms: u64,
}

/// The ticket's text. It reads and writes as the plain string; its `Debug` names only its
/// length, so no log or error carries it.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct WorkspaceTicketText(pub String);

impl fmt::Debug for WorkspaceTicketText {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "WorkspaceTicketText(<{} bytes>)", self.0.len())
    }
}

/// The checked launch settings. No `Debug`: it holds the ticket.
pub struct RemoteLinkLaunch {
    pub socket: PathBuf,
    pub endpoint: EndpointRef,
    pub machine_id: MachineId,
    pub peer: PeerIdentityRecord,
    pub ticket: WorkspaceTicketBytes,
    pub central_session_list: Option<SocketAddr>,
    pub sessions: FixedLinkSessions,
    pub utc_origin_unix_ms: Option<u64>,
}

/// Why a config is not one the gateway starts or refreshes with. No variant carries the
/// ticket.
#[derive(Debug, thiserror::Error)]
pub enum RemoteLinkConfigError {
    #[error("the config path must be absolute")]
    ConfigPathNotAbsolute,
    #[error("the config file could not be read: {0}")]
    Read(#[from] std::io::Error),
    #[error("the config is not the gateway's remote-link config: {0}")]
    Malformed(#[from] serde_json::Error),
    #[error("the socket path must be absolute")]
    SocketNotAbsolute,
    #[error("the endpoint is not one a gateway target can name")]
    EndpointInvalid,
    #[error("{field} must be a UUIDv7")]
    NotUuidV7 { field: &'static str },
    #[error("the peer's public key is not base64")]
    PeerKeyNotBase64,
    #[error("the peer record is not a daemon identity: {0}")]
    PeerRecord(#[from] MalformedPeerIdentity),
    #[error("the workspace ticket is empty or over the ticket limit")]
    TicketSize,
}

/// Reads and checks the config at `path`.
pub fn read_remote_link_config(path: &Path) -> Result<RemoteLinkLaunch, RemoteLinkConfigError> {
    if !path.is_absolute() {
        return Err(RemoteLinkConfigError::ConfigPathNotAbsolute);
    }
    parse_remote_link_config(&std::fs::read_to_string(path)?)
}

/// Checks the config `text`.
pub fn parse_remote_link_config(text: &str) -> Result<RemoteLinkLaunch, RemoteLinkConfigError> {
    let config: RemoteLinkConfig = serde_json::from_str(text)?;
    if !config.socket.is_absolute() {
        return Err(RemoteLinkConfigError::SocketNotAbsolute);
    }
    if !is_v7(config.machine_id) {
        return Err(RemoteLinkConfigError::NotUuidV7 {
            field: "machine_id",
        });
    }
    let machine_id = MachineId::from_bytes(*config.machine_id.as_bytes()).map_err(|_| {
        RemoteLinkConfigError::NotUuidV7 {
            field: "machine_id",
        }
    })?;
    let peer = peer_record(&config.peer)?;
    let ticket = WorkspaceTicketBytes::new(config.workspace_ticket.0.into_bytes())
        .map_err(|_| RemoteLinkConfigError::TicketSize)?;
    let endpoint = EndpointRef {
        service_id: config.endpoint.service_id,
        endpoint_id: config.endpoint.endpoint_id,
    };
    if !endpoint_can_be_named(&endpoint) {
        return Err(RemoteLinkConfigError::EndpointInvalid);
    }
    let sessions = FixedLinkSessions::new(config.sessions.into_iter().map(
        |(session_id, attachment_generation)| {
            (
                SessionRef {
                    endpoint: endpoint.clone(),
                    session_id: session_id.clone(),
                },
                LinkSessionRef {
                    session_id,
                    history: attachment_generation,
                },
            )
        },
    ));
    Ok(RemoteLinkLaunch {
        socket: config.socket,
        endpoint,
        machine_id,
        peer,
        ticket,
        central_session_list: config.central_session_list,
        sessions,
        utc_origin_unix_ms: config.utc_origin_unix_ms,
    })
}

/// Whether a target on `endpoint` can pass the contract's `SessionRef::is_valid`, which is
/// where the endpoint's rules live: a gateway serving an endpoint no target can name would
/// refuse every call, so it is refused at startup instead. The session id is any valid one.
fn endpoint_can_be_named(endpoint: &EndpointRef) -> bool {
    SessionRef {
        endpoint: endpoint.clone(),
        session_id: "s".to_owned(),
    }
    .is_valid()
}

fn is_v7(id: Uuid) -> bool {
    id.get_version_num() == 7 && id.get_variant() == Variant::RFC4122
}

/// The record, checked the way the directory checks a feed row before it is taken.
fn peer_record(config: &PeerRecordConfig) -> Result<PeerIdentityRecord, RemoteLinkConfigError> {
    let public_key = base64::engine::general_purpose::STANDARD
        .decode(&config.public_key_base64)
        .map_err(|_| RemoteLinkConfigError::PeerKeyNotBase64)?;
    let record = PeerIdentityRecord {
        algorithm: PeerIdentityAlgorithm::MlDsa65,
        public_key,
        identity_key_id: config.identity_key_id,
        generation: config.generation,
        machine_id: config.machine_id,
        organization_id: config.organization_id,
        address: config.address,
        not_after_unix_ms: config.not_after_unix_ms,
    };
    PeerIdentity::try_from(record.clone())?;
    Ok(record)
}

#[cfg(test)]
#[path = "remote_cli_config_test.rs"]
mod tests;
