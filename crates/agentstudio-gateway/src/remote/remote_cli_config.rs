//! The `agentstudio-gateway --remote-link` launch config (gw/DEL-02 CLI wiring): one JSON
//! file naming the gateway's socket, the far Mac's endpoint, the daemon's directory record
//! as Central introduced it, where the workspace ticket and the session list come from, and
//! any sessions this gateway may read before Central lists them.
//!
//! The ticket comes from exactly one place. `central_person_link` names Central's
//! Person-Link for the reader (`sessions/DEL-22`, `sessions/DEL-23`): the gateway asks it for
//! the ticket and for the session list, and refreshes the ticket from it. Otherwise the staged
//! stand-in: `workspace_ticket` is given here and read again on `SIGHUP`, with the session
//! list, if any, from `central_session_list`. The record is given in this file either way,
//! until Central's introduction feed reaches the gateway. The ticket and the bearer are
//! credentials: nothing here prints them.
//!
//! Untrusted text is parsed here, where it enters: unknown fields are refused, the socket
//! path must be absolute, every id must be a UUIDv7, the record must be a well-formed
//! ML-DSA-65 daemon identity, and the Person-Link's URL and bearer what Central's gate reads.

use std::collections::BTreeMap;
use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use agentstudio_gateway_contract::session_contract::EndpointRef;
#[cfg(feature = "staged-peer-pin")]
use agentstudio_gateway_contract::session_contract::SessionRef;
use agentstudio_link_core::{MalformedPeerIdentity, PeerIdentityRecord};
use agentstudio_link_wire::WorkspaceTicketBytes;
#[cfg(feature = "staged-peer-pin")]
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use workspace_capability_ticket::MachineId;
#[cfg(feature = "staged-peer-pin")]
use {
    super::person_link_settings::PersonLinkUrl,
    agentstudio_link_core::{PeerIdentity, PeerIdentityAlgorithm},
    agentstudio_link_wire::SessionRef as LinkSessionRef,
    uuid::Variant,
};

use crate::peer_auth::GatewayPeerAuth;
#[cfg(feature = "staged-peer-pin")]
use crate::session::gateway_scope::GatewayScope;
use crate::session::gateway_scope::SessionRoutes;

#[cfg(feature = "staged-authority")]
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StagedPeerAuth {
    StagedUidOnly,
}

#[cfg(feature = "staged-authority")]
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StagedPeerPolicy {
    pub identifier: String,
    pub allowed_cdhash_hex: String,
}

use super::link_session_addresses::FixedLinkSessions;
use super::person_link_settings::{PersonLinkSettingError, PersonLinkSettings};

/// The config file as written.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteLinkConfig {
    /// The gateway's Unix socket, in an owner-private (0700) directory.
    pub socket: PathBuf,
    /// The primary endpoint supplies the service id for the entire machine.
    pub endpoint: RemoteEndpointConfig,
    #[serde(default)]
    pub extra_endpoints: Vec<String>,
    #[cfg(feature = "staged-authority")]
    #[serde(default)]
    pub session_endpoints: BTreeMap<String, String>,
    #[cfg(feature = "staged-authority")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_auth: Option<StagedPeerAuth>,
    #[cfg(feature = "staged-authority")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged_peer_policy: Option<StagedPeerPolicy>,
    /// The machine whose directory record the gateway dials.
    pub machine_id: Uuid,
    /// The daemon's directory record, as Central introduced it.
    pub peer: PeerRecordConfig,
    /// Stand-in: Central's signed workspace ticket, as Central issued it. Absent exactly when
    /// `central_person_link` is given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_ticket: Option<WorkspaceTicketText>,
    /// Central's Person-Link for the reader: the ticket, its refresh and the session list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub central_person_link: Option<CentralPersonLinkConfig>,
    /// Stand-in: Central's session list (`GET /v1/sessions`). Absent with no
    /// `central_person_link`, `session_list` is out of scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub central_session_list: Option<SocketAddr>,
    /// Session id to the attachment generation the daemon's read address names, readable
    /// before any list. A session not listed is denied without a read.
    #[serde(default)]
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

/// Central's Person-Link as written.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CentralPersonLinkConfig {
    /// `ws[s]://<host>/v1/organizations/<org>/ws/cli`.
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bearer_token: Option<BearerTokenText>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bearer_file: Option<PathBuf>,
    /// The workspaces to ask a ticket for; absent, every workspace the reader may read on the
    /// far Mac.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_ids: Option<Vec<Uuid>>,
}

/// The reader's bearer as written. It reads and writes as the plain string; its `Debug` names
/// only its length.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct BearerTokenText(pub String);

impl fmt::Debug for BearerTokenText {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "BearerTokenText(<{} bytes>)", self.0.len())
    }
}

/// Where the gateway's workspace ticket comes from.
pub enum GatewayTicketSource {
    /// Stand-in: the config's ticket, read again on `SIGHUP`.
    ConfigFile(WorkspaceTicketBytes),
    /// Central's Person-Link, asked before the dial and again before each expiry.
    CentralPersonLink {
        settings: PersonLinkSettings,
        workspace_ids: Option<Vec<workspace_ids::WorkspaceId>>,
    },
}

/// The checked launch settings. No `Debug`: it holds the ticket.
pub struct RemoteLinkLaunch {
    pub socket: PathBuf,
    pub endpoint: EndpointRef,
    pub routes: SessionRoutes,
    pub peer_auth: GatewayPeerAuth,
    pub machine_id: MachineId,
    pub peer: PeerIdentityRecord,
    pub ticket_source: GatewayTicketSource,
    pub central_session_list: Option<SocketAddr>,
    pub sessions: FixedLinkSessions,
    pub utc_origin_unix_ms: Option<u64>,
}

impl RemoteLinkLaunch {
    /// The far Mac's machine id as Central's calls spell it.
    pub fn central_machine_id(&self) -> Option<workspace_ids::MachineId> {
        Uuid::from_bytes(*self.machine_id.as_bytes())
            .hyphenated()
            .to_string()
            .parse()
            .ok()
    }
}

/// Why a config is not one the gateway starts or refreshes with. No variant carries the
/// ticket.
#[derive(Debug, thiserror::Error)]
pub enum RemoteLinkConfigError {
    #[error("{field} requires a staged build")]
    StagedFeatureRequired { field: &'static str },
    #[error("provide at most one bearer source and use absolute file paths")]
    InvalidBearerSource,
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
    #[error("invalid or conflicting staged peer policy")]
    InvalidPeerPolicy,
    #[error("{field} must be a UUIDv7")]
    NotUuidV7 { field: &'static str },
    #[error("the peer's public key is not base64")]
    PeerKeyNotBase64,
    #[error("the peer record is not a daemon identity: {0}")]
    PeerRecord(#[from] MalformedPeerIdentity),
    #[error("the workspace ticket is empty or over the ticket limit")]
    TicketSize,
    #[error(
        "give either central_person_link or workspace_ticket (with central_session_list, if any), not both or neither"
    )]
    TicketSourceAmbiguous,
    #[error("central_person_link: {0}")]
    PersonLink(#[from] PersonLinkSettingError),
}

/// Reads and checks the config at `path`.
pub fn read_remote_link_config(path: &Path) -> Result<RemoteLinkLaunch, RemoteLinkConfigError> {
    if !path.is_absolute() {
        return Err(RemoteLinkConfigError::ConfigPathNotAbsolute);
    }
    parse_remote_link_config(&zeroize::Zeroizing::new(std::fs::read_to_string(path)?))
}

/// Checks the config `text`.
pub fn parse_remote_link_config(text: &str) -> Result<RemoteLinkLaunch, RemoteLinkConfigError> {
    #[cfg(not(feature = "staged-peer-pin"))]
    {
        #[derive(Deserialize)]
        struct PinPresence {
            #[serde(rename = "peer")]
            _peer: serde::de::IgnoredAny,
        }
        let _: PinPresence = serde_json::from_str(text)?;
        Err(RemoteLinkConfigError::StagedFeatureRequired { field: "peer" })
    }
    #[cfg(feature = "staged-peer-pin")]
    parse_staged_config(text)
}
#[cfg(feature = "staged-peer-pin")]
fn parse_staged_config(text: &str) -> Result<RemoteLinkLaunch, RemoteLinkConfigError> {
    let config: RemoteLinkConfig = serde_json::from_str(text)?;
    #[cfg(not(feature = "staged-authority"))]
    for (field, present) in [
        ("workspace_ticket", config.workspace_ticket.is_some()),
        (
            "central_session_list",
            config.central_session_list.is_some(),
        ),
        ("sessions", !config.sessions.is_empty()),
        (
            "central_person_link.bearer_token",
            config
                .central_person_link
                .as_ref()
                .is_some_and(|link| link.bearer_token.is_some()),
        ),
    ] {
        if present {
            return Err(RemoteLinkConfigError::StagedFeatureRequired { field });
        }
    }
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
    let ticket_source = ticket_source(
        config.workspace_ticket,
        config.central_person_link,
        config.central_session_list.is_some(),
    )?;
    let endpoint = EndpointRef {
        service_id: config.endpoint.service_id,
        endpoint_id: config.endpoint.endpoint_id,
    };
    if !endpoint_can_be_named(&endpoint) {
        return Err(RemoteLinkConfigError::EndpointInvalid);
    }
    let scope = if config.extra_endpoints.is_empty() {
        GatewayScope::Endpoint(endpoint.clone())
    } else {
        let mut endpoints = config
            .extra_endpoints
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>();
        endpoints.insert(endpoint.endpoint_id.clone());
        GatewayScope::machine(endpoint.service_id.clone(), endpoints)
            .map_err(|_| RemoteLinkConfigError::EndpointInvalid)?
    };
    #[cfg(feature = "staged-authority")]
    for id in config.session_endpoints.values() {
        if !scope.allows_endpoint(&EndpointRef {
            service_id: endpoint.service_id.clone(),
            endpoint_id: id.clone(),
        }) {
            return Err(RemoteLinkConfigError::EndpointInvalid);
        }
    }
    let routes = SessionRoutes {
        scope,
        #[cfg(feature = "staged-authority")]
        session_endpoints: config.session_endpoints,
    };
    #[cfg(feature = "staged-authority")]
    let peer_auth = staged_policy(config.peer_auth, config.staged_peer_policy)?;
    #[cfg(not(feature = "staged-authority"))]
    let peer_auth = GatewayPeerAuth::LauncherOnly;
    let sessions = FixedLinkSessions::new(config.sessions.into_iter().filter_map(
        |(session_id, attachment_generation)| {
            Some((
                SessionRef {
                    endpoint: routes.endpoint_for(&session_id)?,
                    session_id: session_id.clone(),
                },
                LinkSessionRef {
                    session_id,
                    history: attachment_generation,
                },
            ))
        },
    ));
    Ok(RemoteLinkLaunch {
        routes,
        peer_auth,
        socket: config.socket,
        endpoint,
        machine_id,
        peer,
        ticket_source,
        central_session_list: config.central_session_list,
        sessions,
        utc_origin_unix_ms: config.utc_origin_unix_ms,
    })
}

#[cfg(feature = "staged-authority")]
fn staged_policy(
    auth: Option<StagedPeerAuth>,
    pin: Option<StagedPeerPolicy>,
) -> Result<GatewayPeerAuth, RemoteLinkConfigError> {
    use RemoteLinkConfigError::InvalidPeerPolicy;
    match (auth, pin) {
        (None, None) => Ok(GatewayPeerAuth::LauncherOnly),
        (Some(StagedPeerAuth::StagedUidOnly), None) => Ok(GatewayPeerAuth::FixtureUidOnly),
        (None, Some(pin))
            if !pin.identifier.is_empty()
                && pin
                    .identifier
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
                && pin.allowed_cdhash_hex.len() == 40
                && pin.allowed_cdhash_hex.is_ascii() =>
        {
            let mut cdhash = [0; 20];
            for (byte, pair) in cdhash
                .iter_mut()
                .zip(pin.allowed_cdhash_hex.as_bytes().as_chunks::<2>().0)
            {
                *byte = u8::from_str_radix(
                    std::str::from_utf8(pair).map_err(|_| InvalidPeerPolicy)?,
                    16,
                )
                .map_err(|_| InvalidPeerPolicy)?;
            }
            Ok(GatewayPeerAuth::StagedPin {
                identifier: pin.identifier,
                cdhash,
            })
        }
        _ => Err(InvalidPeerPolicy),
    }
}

/// Exactly one ticket source. Central's Person-Link also answers the session list, so it
/// takes no HTTP stand-in list beside it.
#[cfg(feature = "staged-peer-pin")]
fn person_settings(
    link: CentralPersonLinkConfig,
) -> Result<PersonLinkSettings, RemoteLinkConfigError> {
    use super::person_link_settings::{
        PersonUpgradeCredentialProvider, UnconfiguredPersonProvider,
    };
    let url = PersonLinkUrl::parse(&link.url)?;
    let provider: Box<dyn PersonUpgradeCredentialProvider> =
        match (link.bearer_token, link.bearer_file) {
            (None, None) => Box::new(UnconfiguredPersonProvider),
            #[cfg(feature = "staged-authority")]
            (Some(token), None) => {
                use super::person_link_settings::{
                    PersonBearerToken, PersonUpgradeCredential, SingleUseConfigBearerProvider,
                };
                let bearer =
                    PersonBearerToken::from_bytes(zeroize::Zeroizing::new(token.0.into_bytes()))?;
                Box::new(SingleUseConfigBearerProvider(Some(
                    PersonUpgradeCredential::new(url.clone(), bearer),
                )))
            }
            #[cfg(feature = "staged-bearer-file")]
            (None, Some(path)) if path.is_absolute() => {
                Box::new(super::staged_bearer_file::RuntimeFileSingleUseBearerProvider(path))
            }
            #[cfg(not(feature = "staged-bearer-file"))]
            (None, Some(_)) => {
                return Err(RemoteLinkConfigError::StagedFeatureRequired {
                    field: "central_person_link.bearer_file",
                });
            }
            _ => return Err(RemoteLinkConfigError::InvalidBearerSource),
        };
    Ok(PersonLinkSettings { url, provider })
}

#[cfg(feature = "staged-peer-pin")]
fn ticket_source(
    workspace_ticket: Option<WorkspaceTicketText>,
    central_person_link: Option<CentralPersonLinkConfig>,
    has_stand_in_list: bool,
) -> Result<GatewayTicketSource, RemoteLinkConfigError> {
    match (workspace_ticket, central_person_link) {
        (Some(ticket), None) => Ok(GatewayTicketSource::ConfigFile(
            WorkspaceTicketBytes::new(ticket.0.into_bytes())
                .map_err(|_| RemoteLinkConfigError::TicketSize)?,
        )),
        (None, Some(mut link)) if !has_stand_in_list => {
            let workspace_ids = link
                .workspace_ids
                .take()
                .map(|ids| {
                    ids.into_iter()
                        .map(|id| {
                            is_v7(id)
                                .then(|| id.hyphenated().to_string().parse().ok())
                                .flatten()
                                .ok_or(RemoteLinkConfigError::NotUuidV7 {
                                    field: "central_person_link.workspace_ids",
                                })
                        })
                        .collect::<Result<Vec<_>, _>>()
                })
                .transpose()?;
            Ok(GatewayTicketSource::CentralPersonLink {
                settings: person_settings(link)?,
                workspace_ids,
            })
        }
        _ => Err(RemoteLinkConfigError::TicketSourceAmbiguous),
    }
}

/// Whether a target on `endpoint` can pass the contract's `SessionRef::is_valid`, which is
/// where the endpoint's rules live: a gateway serving an endpoint no target can name would
/// refuse every call, so it is refused at startup instead. The session id is any valid one.
#[cfg(feature = "staged-peer-pin")]
fn endpoint_can_be_named(endpoint: &EndpointRef) -> bool {
    SessionRef {
        endpoint: endpoint.clone(),
        session_id: "s".to_owned(),
    }
    .is_valid()
}

#[cfg(feature = "staged-peer-pin")]
fn is_v7(id: Uuid) -> bool {
    id.get_version_num() == 7 && id.get_variant() == Variant::RFC4122
}

/// The record, checked the way the directory checks a feed row before it is taken.
#[cfg(feature = "staged-peer-pin")]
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

#[cfg(all(test, not(feature = "staged-authority")))]
#[path = "remote_refusals_test.rs"]
mod refusal_tests;
