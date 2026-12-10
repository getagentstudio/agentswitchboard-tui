//! The `agentstudio-daemon` launch config (gw/DEL-02 CLI wiring): one JSON file naming where
//! the daemon listens, the Router it bridges to, its identity files, and the ticket authority
//! it checks every read against.
//!
//! Staged stand-in: Central's ticket keys, the authority feed's fences and the session to
//! workspace table are given in this file, and the fences and table are read again on
//! `SIGHUP`, until Central's live push feed and the daemon's enrollment are designed and
//! built. The file names the private key's path, never its bytes.
//!
//! Untrusted text is parsed here, where it enters: unknown fields are refused, every id must
//! be a UUIDv7, every path absolute, and every key exactly an ML-DSA-65 public key. Nothing
//! the daemon reads is defaulted.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use agentstudio_link_core::{AuthorityFeedEpoch, AuthorityFenceState};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use uuid::{Uuid, Variant};
use workspace_capability_ticket::{
    KeyAlgorithm, KeyPurpose, KeyState, KeyValidationStatus, MachineId, OrganizationId, PersonId,
    TicketKeyEntry, TicketKeyId, TicketKeySetError, ValidatedTicketKeySet, WorkspaceId,
};

use crate::session_workspace_directory::FixedSessionWorkspaces;

/// The config file as written.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DaemonCliConfig {
    /// Where the daemon listens for the gateway (UDP).
    pub bind: SocketAddr,
    /// The Router's `/mcp/session` listener on this Mac.
    pub router: SocketAddr,
    pub machine_id: Uuid,
    pub organization_id: Uuid,
    /// The identity generation the daemon's certificate carries.
    pub serving_generation: u64,
    pub cert_pem_path: PathBuf,
    pub key_pem_path: PathBuf,
    /// Central's key set generation (`central_revocation_log.seq`).
    pub key_set_generation: u64,
    pub verifying_keys: Vec<VerifyingKeyConfig>,
    pub authority_fence: AuthorityFenceConfig,
    /// Session id to the workspace it belongs to; a session not listed is read by no one.
    pub sessions: BTreeMap<String, Uuid>,
    /// The UTC reading, in Unix milliseconds, the process's one clock starts at. Absent, the
    /// clock reads the system clock once at launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utc_origin_unix_ms: Option<u64>,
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

/// What a reload replaces: the fences and the session table.
#[derive(Clone, Debug)]
pub struct DaemonReloadable {
    pub fence: AuthorityFenceState,
    pub sessions: FixedSessionWorkspaces,
}

/// The checked launch settings.
#[derive(Clone, Debug)]
pub struct DaemonLaunch {
    pub bind: SocketAddr,
    pub router: SocketAddr,
    pub machine_id: MachineId,
    pub organization_id: OrganizationId,
    pub serving_generation: u64,
    pub certificate: PathBuf,
    pub private_key: PathBuf,
    pub key_set: ValidatedTicketKeySet,
    pub reloadable: DaemonReloadable,
    pub utc_origin_unix_ms: Option<u64>,
}

impl DaemonLaunch {
    /// This Mac's machine id as the Router's read addresses spell it.
    pub fn machine_text(&self) -> String {
        Uuid::from_bytes(*self.machine_id.as_bytes())
            .hyphenated()
            .to_string()
    }
}

/// Why a config is not one the daemon starts or reloads with. No variant carries key bytes.
#[derive(Debug, thiserror::Error)]
pub enum DaemonConfigError {
    #[error("the config path must be absolute")]
    ConfigPathNotAbsolute,
    #[error("the config file could not be read: {0}")]
    Read(#[from] std::io::Error),
    #[error("the config is not the daemon's config: {0}")]
    Malformed(#[from] serde_json::Error),
    #[error("{field} must be an absolute path")]
    PathNotAbsolute { field: &'static str },
    #[error("{field} must be a UUIDv7")]
    NotUuidV7 { field: &'static str },
    #[error("verifying key {kid} is not base64")]
    KeyNotBase64 { kid: Uuid },
    #[error("Central's key set is refused: {0}")]
    KeySet(#[from] TicketKeySetError),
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
    let config: DaemonCliConfig = serde_json::from_str(text)?;
    let absolute = |path: PathBuf, field| {
        path.is_absolute()
            .then_some(path)
            .ok_or(DaemonConfigError::PathNotAbsolute { field })
    };
    Ok(DaemonLaunch {
        bind: config.bind,
        router: config.router,
        machine_id: v7_id(config.machine_id, "machine_id", MachineId::from_bytes)?,
        organization_id: v7_id(
            config.organization_id,
            "organization_id",
            OrganizationId::from_bytes,
        )?,
        serving_generation: config.serving_generation,
        certificate: absolute(config.cert_pem_path, "cert_pem_path")?,
        private_key: absolute(config.key_pem_path, "key_pem_path")?,
        key_set: key_set(config.key_set_generation, &config.verifying_keys)?,
        reloadable: DaemonReloadable {
            fence: fence(&config.authority_fence)?,
            sessions: sessions(&config.sessions)?,
        },
        utc_origin_unix_ms: config.utc_origin_unix_ms,
    })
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

fn sessions(table: &BTreeMap<String, Uuid>) -> Result<FixedSessionWorkspaces, DaemonConfigError> {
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
