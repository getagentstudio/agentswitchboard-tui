//! The `agentstudio-daemon` launch config (gw/DEL-02 CLI wiring): one JSON file naming where
//! the daemon listens, the Router it bridges to, its optional public diagnostic, and where the ticket
//! authority it checks every read against comes from.
//!
//! Central's Machine-Link and Person-Link are mutually exclusive. Static keys,
//! fences and file-backed workspace bindings are synthetic fixtures only.
//!
//! Untrusted text is parsed here, where it enters: unknown fields are refused, every id must
//! be a UUIDv7, every path absolute, every key exactly an ML-DSA-65 public key, and the link's
//! URL and token what Central's gate reads. An omitted session table grants no access.

use std::collections::BTreeMap;
use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use crate::person_authority_settings::{
    InvalidPersonUrl, PersonAuthoritySettings, PersonAuthorityUrl,
};
#[cfg(feature = "staged-authority")]
use agentstudio_link_core::AuthorityFeedEpoch;
use agentstudio_link_core::AuthorityFenceState;
#[cfg(feature = "staged-authority")]
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use uuid::{Uuid, Variant};
#[cfg(feature = "staged-authority")]
use workspace_capability_ticket::{
    KeyAlgorithm, KeyPurpose, KeyState, KeyValidationStatus, TicketKeyEntry, TicketKeyId,
    WorkspaceId,
};
use workspace_capability_ticket::{
    MachineId, OrganizationId, PersonId, TicketKeySetError, ValidatedTicketKeySet,
};

use crate::machine_link_settings::{
    MachineBearerToken, MachineLinkSettingError, MachineLinkSettings, MachineLinkUrl,
};
use crate::session_workspace_directory::FixedSessionWorkspaces;

/// The config file as written.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DaemonCliConfig {
    /// Where the daemon listens for the gateway (UDP).
    pub bind: SocketAddr,
    /// The Router's `/mcp/session` listener on this Mac.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub router: Option<SocketAddr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub router_broker: Option<RouterBrokerDaemonConfig>,
    pub machine_id: Uuid,
    pub organization_id: Uuid,
    /// Direct launches supply this. Registered launches take it from the lease.
    #[serde(default)]
    pub serving_generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cert_pem_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_pem_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_public_key_out: Option<PathBuf>,
    /// Central's Machine-Link, whose ticket authority feed the daemon reads live. Given, the
    /// three static authority fields below are absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub central_authority_link: Option<CentralMachineLinkConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub central_person_authority_link: Option<CentralPersonAuthorityLinkConfig>,
    /// Stand-in: Central's key set generation (`central_revocation_log.seq`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_set_generation: Option<u64>,
    /// Stand-in: Central's active ticket signing keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifying_keys: Option<Vec<VerifyingKeyConfig>>,
    /// Stand-in: the authority feed's fences, read again on `SIGHUP`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority_fence: Option<AuthorityFenceConfig>,
    /// The Router's read-only session log. Mutually exclusive with a nonempty sessions map.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_log_path: Option<PathBuf>,
    /// Static session bindings for launches without a Router log.
    #[serde(default)]
    pub sessions: BTreeMap<String, Uuid>,
    /// The UTC reading, in Unix milliseconds, the process's one clock starts at. Absent, the
    /// clock reads the system clock once at launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utc_origin_unix_ms: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CentralPersonAuthorityLinkConfig {
    pub url: String,
    pub person_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bearer_file: Option<PathBuf>,
}

/// Central's Machine-Link as written.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CentralMachineLinkConfig {
    /// `ws[s]://<host>/v1/organizations/<org>/link`.
    pub url: String,
    pub machine_token: MachineTokenText,
}

/// The machine token as written. It reads and writes as the plain string; its `Debug` names
/// only its length.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct MachineTokenText(pub String);

impl fmt::Debug for MachineTokenText {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "MachineTokenText(<{} bytes>)", self.0.len())
    }
}

/// One of Central's active ML-DSA-65 ticket signing keys.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VerifyingKeyConfig {
    pub kid: Uuid,
    /// The raw 1,952-byte public key, standard base64.
    pub public_key_base64: String,
}

/// `AuthorityFenceState`, field for field.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AuthorityFenceConfig {
    /// Absent while the feed is unavailable: nothing is admitted.
    pub feed_epoch: Option<Uuid>,
    pub organization_revision: Option<i64>,
    pub person_revisions: BTreeMap<Uuid, i64>,
    pub workspace_auth_epochs: Vec<WorkspaceAuthEpochConfig>,
    pub allowance_generations: BTreeMap<Uuid, u64>,
    pub removed_kids: Vec<Uuid>,
    pub daemon_identity_generation: u64,
}

/// One person's authorization epoch for one workspace.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceAuthEpochConfig {
    pub person_id: Uuid,
    pub workspace_id: Uuid,
    pub epoch: u64,
}

/// Where the daemon's ticket authority comes from.
#[derive(Clone, Debug)]
pub enum DaemonAuthoritySource {
    /// Stand-in: keys and fences from this file; the fences are read again on `SIGHUP`.
    #[cfg(feature = "staged-authority")]
    ConfigFile {
        key_set: ValidatedTicketKeySet,
        fence: AuthorityFenceState,
    },
    /// Central's live ticket authority feed over its Machine-Link.
    CentralMachineLink(MachineLinkSettings),
    CentralPersonAuthorityLink(PersonAuthoritySettings),
}

/// The single source of session membership for this daemon's lifetime.
#[derive(Clone, Debug)]
pub enum DaemonSessionWorkspaceSource {
    ConfigSessions(FixedSessionWorkspaces),
    SessionLog(PathBuf),
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RouterBrokerDaemonConfig {
    #[cfg(debug_assertions)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub router_root: Option<PathBuf>,
}

impl RouterBrokerDaemonConfig {
    pub fn socket_paths(
        &self,
    ) -> std::io::Result<agentstudio_router_broker::peer_transport::BrokerSocketPaths> {
        #[cfg(debug_assertions)]
        if let Some(root) = &self.router_root {
            return agentstudio_router_broker::peer_transport::broker_socket_paths_for_router_root(
                root,
            );
        }
        agentstudio_router_broker::broker_socket_paths()
    }
}

#[derive(Clone, Debug)]
pub struct DirectDaemonSettings {
    pub router: SocketAddr,
    pub peer_public_key_out: Option<PathBuf>,
    pub serving_generation: u64,
    pub authority: DaemonAuthoritySource,
    pub session_workspaces: DaemonSessionWorkspaceSource,
}

#[derive(Clone, Debug)]
pub enum DaemonLaunchMode {
    Direct(Box<DirectDaemonSettings>),
    RouterBroker(RouterBrokerDaemonConfig),
}

/// The checked launch settings.
#[derive(Clone, Debug)]
pub struct DaemonLaunch {
    pub bind: SocketAddr,
    pub mode: DaemonLaunchMode,
    pub machine_id: MachineId,
    pub organization_id: OrganizationId,
    pub utc_origin_unix_ms: Option<u64>,
}

impl DaemonLaunch {
    /// This Mac's machine id as the Router's read addresses spell it.
    pub fn machine_text(&self) -> String {
        Uuid::from_bytes(*self.machine_id.as_bytes())
            .hyphenated()
            .to_string()
    }

    /// The key set and fences the daemon starts with: the file's, or, on Central's link,
    /// none at all (no feed epoch, so nothing is admitted until the feed is whole).
    pub fn starting_authority(
        &self,
    ) -> Result<(ValidatedTicketKeySet, AuthorityFenceState), TicketKeySetError> {
        let generation = match &self.mode {
            DaemonLaunchMode::RouterBroker(_) => 0,
            DaemonLaunchMode::Direct(direct) => {
                #[cfg(feature = "staged-authority")]
                if let DaemonAuthoritySource::ConfigFile { key_set, fence } = &direct.authority {
                    return Ok((key_set.clone(), fence.clone()));
                }
                direct.serving_generation
            }
        };
        Ok((
            ValidatedTicketKeySet::try_new(0, [])?,
            AuthorityFenceState {
                daemon_identity_generation: generation,
                ..AuthorityFenceState::default()
            },
        ))
    }
}

/// Why a config is not one the daemon starts or reloads with. No variant carries key bytes.
#[derive(Debug, thiserror::Error)]
pub enum DaemonConfigError {
    #[error("give exactly one of router or router_broker")]
    RouterSourceAmbiguous,
    #[error("router_broker assigns the serving generation")]
    BrokerGenerationConflict,
    #[error(
        "router_broker registers the daemon identity through the broker, not peer_public_key_out"
    )]
    BrokerPeerPublicKeyOutRefused,
    #[error("non-loopback bind addresses are refused until DEL-06 Retry validation ships")]
    NonLoopbackBindRefused,
    #[error("the config path must be absolute")]
    ConfigPathNotAbsolute,
    #[error("{field} is retired, daemon identities are generated in memory")]
    DiskIdentityRetired { field: &'static str },
    #[error("the config file could not be read: {0}")]
    Read(#[from] std::io::Error),
    #[error("malformed daemon config")]
    Malformed(#[from] serde_json::Error),
    #[error("{field} must be an absolute path")]
    PathNotAbsolute { field: &'static str },
    #[error("{field} must be a UUIDv7")]
    NotUuidV7 { field: &'static str },
    #[error("verifying key {kid} is not base64")]
    KeyNotBase64 { kid: Uuid },
    #[error("Central's key set is refused: {0}")]
    KeySet(#[from] TicketKeySetError),
    #[error("give exactly one ticket authority source")]
    AuthoritySourceAmbiguous,
    #[error("{field} requires a staged build")]
    StagedFeatureRequired { field: &'static str },
    #[error("central_person_authority_link: {0}")]
    PersonLink(#[from] InvalidPersonUrl),
    #[error("give either session_log_path or sessions, not both")]
    SessionWorkspaceSourceAmbiguous,
    #[error("central_authority_link: {0}")]
    MachineLink(#[from] MachineLinkSettingError),
}

/// Reads and checks the config at `path`.
pub fn read_daemon_config(path: &Path) -> Result<DaemonLaunch, DaemonConfigError> {
    if !path.is_absolute() {
        return Err(DaemonConfigError::ConfigPathNotAbsolute);
    }
    parse_daemon_config(&std::fs::read_to_string(path)?)
}

/// Checks the config `text`.
pub fn parse_daemon_config(text: &str) -> Result<DaemonLaunch, DaemonConfigError> {
    let mut config: DaemonCliConfig = serde_json::from_str(text)?;
    if (!cfg!(feature = "staged-authority") || config.router_broker.is_some())
        && !config.bind.ip().is_loopback()
    {
        return Err(DaemonConfigError::NonLoopbackBindRefused);
    }
    for (field, path) in [
        ("cert_pem_path", &config.cert_pem_path),
        ("key_pem_path", &config.key_pem_path),
    ] {
        if path.is_some() {
            return Err(DaemonConfigError::DiskIdentityRetired { field });
        }
    }
    let absolute = |path: PathBuf, field| {
        path.is_absolute()
            .then_some(path)
            .ok_or(DaemonConfigError::PathNotAbsolute { field })
    };
    let mode = match (config.router, config.router_broker.take()) {
        (None, Some(broker)) => {
            if config.peer_public_key_out.is_some() {
                return Err(DaemonConfigError::BrokerPeerPublicKeyOutRefused);
            }
            if config.serving_generation != 0 {
                return Err(DaemonConfigError::BrokerGenerationConflict);
            }
            if config.central_authority_link.is_some()
                || config.central_person_authority_link.is_some()
                || config.key_set_generation.is_some()
                || config.verifying_keys.is_some()
                || config.authority_fence.is_some()
                || config.session_log_path.is_some()
                || !config.sessions.is_empty()
            {
                return Err(DaemonConfigError::AuthoritySourceAmbiguous);
            }
            #[cfg(debug_assertions)]
            if broker
                .router_root
                .as_ref()
                .is_some_and(|root| !root.is_absolute())
            {
                return Err(DaemonConfigError::PathNotAbsolute {
                    field: "router_broker.router_root",
                });
            }
            DaemonLaunchMode::RouterBroker(broker)
        }
        (Some(router), None) => {
            let authority = authority_source(&config)?;
            #[cfg(not(feature = "staged-authority"))]
            let session_workspaces = {
                if config.session_log_path.is_some() {
                    return Err(DaemonConfigError::StagedFeatureRequired {
                        field: "session_log_path",
                    });
                }
                if !config.sessions.is_empty() {
                    return Err(DaemonConfigError::StagedFeatureRequired { field: "sessions" });
                }
                DaemonSessionWorkspaceSource::ConfigSessions(FixedSessionWorkspaces::default())
            };
            #[cfg(feature = "staged-authority")]
            let session_workspaces = match config.session_log_path {
                Some(_) if !config.sessions.is_empty() => {
                    return Err(DaemonConfigError::SessionWorkspaceSourceAmbiguous);
                }
                Some(path) => {
                    DaemonSessionWorkspaceSource::SessionLog(absolute(path, "session_log_path")?)
                }
                None => {
                    DaemonSessionWorkspaceSource::ConfigSessions(parse_sessions(&config.sessions)?)
                }
            };

            DaemonLaunchMode::Direct(Box::new(DirectDaemonSettings {
                router,
                peer_public_key_out: config
                    .peer_public_key_out
                    .map(|p| absolute(p, "peer_public_key_out"))
                    .transpose()?,
                authority,
                session_workspaces,
                serving_generation: config.serving_generation,
            }))
        }
        _ => return Err(DaemonConfigError::RouterSourceAmbiguous),
    };
    Ok(DaemonLaunch {
        bind: config.bind,
        mode,
        machine_id: v7_id(config.machine_id, "machine_id", MachineId::from_bytes)?,
        organization_id: v7_id(
            config.organization_id,
            "organization_id",
            OrganizationId::from_bytes,
        )?,
        utc_origin_unix_ms: config.utc_origin_unix_ms,
    })
}

fn authority_source(config: &DaemonCliConfig) -> Result<DaemonAuthoritySource, DaemonConfigError> {
    use DaemonConfigError::{AuthoritySourceAmbiguous, NotUuidV7};
    let machine = || {
        let err = || NotUuidV7 {
            field: "machine_id",
        };
        if !is_v7(config.machine_id) {
            return Err(err());
        }
        config
            .machine_id
            .to_string()
            .parse::<workspace_ids::MachineId>()
            .map_err(|_| err())
    };
    match (
        &config.central_authority_link,
        &config.central_person_authority_link,
        config.key_set_generation,
        &config.verifying_keys,
        &config.authority_fence,
    ) {
        (Some(link), None, None, None, None) => Ok(DaemonAuthoritySource::CentralMachineLink(
            MachineLinkSettings {
                target_machine_id: machine()?,
                url: MachineLinkUrl::parse(&link.url)?,
                machine_token: MachineBearerToken::parse(&link.machine_token.0)?,
            },
        )),
        (None, Some(link), None, None, None) => {
            #[cfg(not(feature = "staged-bearer-file"))]
            if link.bearer_file.is_some() {
                return Err(DaemonConfigError::StagedFeatureRequired {
                    field: "central_person_authority_link.bearer_file",
                });
            }
            #[cfg(feature = "staged-bearer-file")]
            if link.bearer_file.as_ref().is_some_and(|p| !p.is_absolute()) {
                return Err(DaemonConfigError::PathNotAbsolute {
                    field: "central_person_authority_link.bearer_file",
                });
            }
            let field = "person_id";
            let id = Uuid::try_parse(&link.person_id)
                .ok()
                .filter(|id| id.to_string() == link.person_id)
                .ok_or(NotUuidV7 { field })?;
            Ok(DaemonAuthoritySource::CentralPersonAuthorityLink(
                PersonAuthoritySettings {
                    url: PersonAuthorityUrl::parse(&link.url, config.organization_id)?,
                    person_id: v7_id(id, field, PersonId::from_bytes)?,
                    target_machine_id: machine()?,
                    #[cfg(feature = "staged-bearer-file")]
                    bearer_file: link.bearer_file.clone(),
                },
            ))
        }
        #[cfg(feature = "staged-authority")]
        (None, None, Some(generation), Some(keys), Some(fences)) => {
            Ok(DaemonAuthoritySource::ConfigFile {
                key_set: key_set(generation, keys)?,
                fence: fence(fences)?,
            })
        }
        #[cfg(not(feature = "staged-authority"))]
        (None, None, Some(_), Some(_), Some(_)) => Err(DaemonConfigError::StagedFeatureRequired {
            field: "ConfigFile authority",
        }),
        _ => Err(AuthoritySourceAmbiguous),
    }
}

fn is_v7(id: Uuid) -> bool {
    id.get_version_num() == 7 && id.get_variant() == Variant::RFC4122
}

/// One of the ticket crate's UUIDv7 ids, built through its own constructor.
fn v7_id<Id, Refusal>(
    id: Uuid,
    field: &'static str,
    from_bytes: impl FnOnce([u8; 16]) -> Result<Id, Refusal>,
) -> Result<Id, DaemonConfigError> {
    if !is_v7(id) {
        return Err(DaemonConfigError::NotUuidV7 { field });
    }
    from_bytes(*id.as_bytes()).map_err(|_| DaemonConfigError::NotUuidV7 { field })
}

/// Central's keys as the daemon holds them. The file is the operator's copy of what
/// Central's key feed publishes after unwrap-and-derive; the stand-in trusts it as such.
#[cfg(feature = "staged-authority")]
fn key_set(
    generation: u64,
    keys: &[VerifyingKeyConfig],
) -> Result<ValidatedTicketKeySet, DaemonConfigError> {
    let entries = keys
        .iter()
        .map(|key| {
            let public_key = base64::engine::general_purpose::STANDARD
                .decode(&key.public_key_base64)
                .map_err(|_| DaemonConfigError::KeyNotBase64 { kid: key.kid })?;
            Ok(TicketKeyEntry {
                kid: v7_id(key.kid, "verifying_keys.kid", TicketKeyId::from_bytes)?,
                algorithm: KeyAlgorithm::MlDsa65,
                purpose: KeyPurpose::WorkspaceCapabilityTicket,
                state: KeyState::Active,
                public_key,
                validation: KeyValidationStatus::ValidatedByUnwrapAndDerive,
            })
        })
        .collect::<Result<Vec<_>, DaemonConfigError>>()?;
    Ok(ValidatedTicketKeySet::try_new(generation, entries)?)
}

#[cfg(feature = "staged-authority")]
fn fence(config: &AuthorityFenceConfig) -> Result<AuthorityFenceState, DaemonConfigError> {
    let person = |id| v7_id(id, "authority_fence person id", PersonId::from_bytes);
    let workspace = |id| v7_id(id, "authority_fence workspace id", WorkspaceId::from_bytes);
    let feed_epoch = config
        .feed_epoch
        .map(|epoch| {
            AuthorityFeedEpoch::new(epoch).ok_or(DaemonConfigError::NotUuidV7 {
                field: "authority_fence.feed_epoch",
            })
        })
        .transpose()?;
    let mut fence = AuthorityFenceState {
        feed_epoch,
        organization_revision: config.organization_revision,
        daemon_identity_generation: config.daemon_identity_generation,
        ..AuthorityFenceState::default()
    };
    for (id, revision) in &config.person_revisions {
        fence.person_revisions.insert(person(*id)?, *revision);
    }
    for entry in &config.workspace_auth_epochs {
        fence.workspace_auth_epochs.insert(
            (person(entry.person_id)?, workspace(entry.workspace_id)?),
            entry.epoch,
        );
    }
    for (id, generation) in &config.allowance_generations {
        fence
            .allowance_generations
            .insert(workspace(*id)?, *generation);
    }
    for kid in &config.removed_kids {
        fence.removed_kids.insert(v7_id(
            *kid,
            "authority_fence.removed_kids",
            TicketKeyId::from_bytes,
        )?);
    }
    Ok(fence)
}

#[cfg(feature = "staged-authority")]
fn parse_sessions(
    table: &BTreeMap<String, Uuid>,
) -> Result<FixedSessionWorkspaces, DaemonConfigError> {
    let by_session = table
        .iter()
        .map(|(session_id, workspace_id)| {
            Ok((
                session_id.clone(),
                v7_id(
                    *workspace_id,
                    "sessions workspace id",
                    WorkspaceId::from_bytes,
                )?,
            ))
        })
        .collect::<Result<BTreeMap<_, _>, DaemonConfigError>>()?;
    Ok(FixedSessionWorkspaces::new(by_session))
}

#[cfg(test)]
#[path = "daemon_cli_config_test.rs"]
mod tests;
