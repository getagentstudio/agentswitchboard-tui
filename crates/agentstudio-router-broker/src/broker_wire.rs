use central_link_protocol::ticket_authority_feed::{
    RevocationPush, RevocationSyncChunk, RevocationSyncReady, TicketAuthorityRefused,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{io, net::SocketAddr};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use uuid::Uuid;
use workspace_ids::TicketAuthoritySyncId;
use zeroize::Zeroizing;

#[derive(Serialize, Deserialize, Clone, Debug, Eq, PartialEq)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum BrokerUpgradeAttemptOutcome {
    Initial {},
    TransportOrTimeout {},
    CentralUnavailable503 {},
    UpgradeRefused { status: u16 },
    LinkLost {},
}
#[derive(Serialize, Deserialize, Clone, Debug, Eq, PartialEq)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum MintBearerRequest {
    MintPersonUpgradeBearer {
        protocol_version: u8,
        target_machine_id: Uuid,
        previous: BrokerUpgradeAttemptOutcome,
    },
}
#[derive(Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum MintBearerResponse {
    Minted {
        url: String,
        organization_id: Uuid,
        person_id: Uuid,
        target_machine_id: Uuid,
        bearer: Zeroizing<String>,
    },
    Refused {
        reason: MintRefusalReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_after_ms: Option<u64>,
        detail: String,
    },
}
#[derive(Serialize, Deserialize, Clone, Debug, Eq, PartialEq)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum BrokerOpeningRequest {
    SubscribePersonOnMachineAuthority {
        protocol_version: u8,
        sync_id: TicketAuthoritySyncId,
        machine_id: Uuid,
    },
    RegisterDaemonPeerStart {
        protocol_version: u8,
        machine_id: Uuid,
        ml_dsa65_public_key_base64: String,
        loopback_udp_addr: SocketAddr,
    },
    SubscribePeerDirectory {
        protocol_version: u8,
        target_machine_id: Uuid,
    },
    SubscribeSessionWorkspaceBindings {
        protocol_version: u8,
        machine_id: Uuid,
    },
    DescribeLocalEnrollment {
        protocol_version: u8,
    },
}
/// Who this Mac is enrolled as. The Router sends one reply, then closes. It never
/// carries a credential.
#[derive(Serialize, Deserialize, Clone, Debug, Eq, PartialEq)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum LocalEnrollmentReply {
    Described {
        machine_id: Uuid,
        organization_id: Uuid,
        person_id: Uuid,
        service_id: Uuid,
        endpoint_ids: Vec<String>,
        /// Absent while the Router has no Central target.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        person_link_url: Option<String>,
    },
    Refused {
        reason: FeedRefusal,
        detail: String,
    },
}
#[derive(Serialize, Deserialize, Clone, Debug, Eq, PartialEq)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum AuthorityBrokerFrame {
    Refused { frame: TicketAuthorityRefused },
    SyncChunk { frame: RevocationSyncChunk },
    Push { frame: RevocationPush },
    Ready { frame: RevocationSyncReady },
}
#[derive(Serialize, Deserialize, Clone, Debug, Eq, PartialEq)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum RegistrationReply {
    Challenge {
        nonce_hex: String,
        expires_after_ms: u64,
    },
    Registered {
        broker_epoch: Uuid,
        machine_id: Uuid,
        organization_id: Uuid,
        identity_key_id: Uuid,
        serving_generation: u64,
        not_after_unix_ms: u64,
    },
    Refused {
        reason: FeedRefusal,
        detail: String,
    },
}
#[derive(Serialize, Deserialize, Clone, Debug, Eq, PartialEq)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum RegistrationProof {
    RegisterDaemonPeerProof { signature_base64: String },
}
#[derive(Serialize, Deserialize, Clone, Debug, Eq, PartialEq)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum PeerDirectoryBrokerEvent {
    Snapshot {
        broker_epoch: Uuid,
        cursor: u64,
        entries: Vec<BrokerPeerRecord>,
    },
    PeerIdentityChanged {
        broker_epoch: Uuid,
        cursor: u64,
        entry: BrokerPeerRecord,
    },
    PeerLeaseRenewed {
        broker_epoch: Uuid,
        cursor: u64,
        machine_id: Uuid,
        serving_generation: u64,
        identity_key_id: Uuid,
        not_after_unix_ms: u64,
    },
    PeerWithdrawn {
        broker_epoch: Uuid,
        cursor: u64,
        machine_id: Uuid,
    },
    Refused {
        reason: FeedRefusal,
        detail: String,
    },
}
#[derive(Serialize, Deserialize, Clone, Debug, Eq, PartialEq)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum WorkspaceBindingBrokerEvent {
    SnapshotChunk {
        broker_epoch: Uuid,
        revision: u64,
        chunk_index: u32,
        last: bool,
        bindings: Vec<Binding>,
    },
    BindingChanged {
        broker_epoch: Uuid,
        revision: u64,
        binding: Binding,
    },
    Refused {
        reason: FeedRefusal,
        detail: String,
    },
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum MintRefusalReason {
    LoginRequired,
    RateLimited,
    WaitingForFreshCredential,
    AlreadySpent,
    TargetMismatch,
    ProviderUnavailable,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum FeedRefusal {
    Unauthorized,
    ScopeMismatch,
    Unavailable,
}
#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Binding {
    pub service_id: String,
    pub endpoint_id: String,
    pub session_id: String,
    #[serde(deserialize_with = "required_workspace")]
    pub workspace_id: Option<Uuid>,
    pub attachment_generation: u64,
}
fn required_workspace<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Uuid>, D::Error> {
    Option::deserialize(d)
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, Eq, PartialEq)]
pub enum Algorithm {
    #[serde(rename = "ml-dsa-65")]
    MlDsa65,
}
#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BrokerPeerRecord {
    pub machine_id: Uuid,
    pub organization_id: Uuid,
    pub identity_key_id: Uuid,
    pub algorithm: Algorithm,
    pub serving_generation: u64,
    pub ml_dsa65_public_key_base64: String,
    pub udp_addr: SocketAddr,
    pub not_after_unix_ms: u64,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid broker frame")
}
async fn read_bounded<T: DeserializeOwned>(
    stream: &mut (impl AsyncRead + Unpin),
    cap: usize,
) -> io::Result<T> {
    let len = usize::try_from(stream.read_u32().await?).map_err(|_| invalid())?;
    if !(1..=cap).contains(&len) {
        return Err(invalid());
    }
    let mut bytes = Zeroizing::new(vec![0; len]);
    stream.read_exact(&mut bytes).await?;
    serde_json::from_slice(&bytes).map_err(|_| invalid())
}
pub async fn read_secret_frame(
    stream: &mut (impl AsyncRead + Unpin),
) -> io::Result<MintBearerResponse> {
    read_control(stream).await
}
pub async fn read_control<T: DeserializeOwned>(
    stream: &mut (impl AsyncRead + Unpin),
) -> io::Result<T> {
    read_bounded(stream, crate::MAX_BROKER_CONTROL_FRAME_BYTES).await
}
pub async fn read_feed<T: DeserializeOwned>(
    stream: &mut (impl AsyncRead + Unpin),
) -> io::Result<T> {
    read_bounded(stream, crate::MAX_BROKER_FEED_FRAME_BYTES).await
}
pub async fn write_frame(
    stream: &mut (impl AsyncWrite + Unpin),
    frame: &impl Serialize,
    cap: usize,
) -> io::Result<()> {
    let mut bytes = Zeroizing::new(Vec::new());
    serde_json::to_writer(&mut *bytes, frame).map_err(|_| invalid())?;
    if bytes.is_empty() || bytes.len() > cap.min(crate::MAX_BROKER_FEED_FRAME_BYTES) {
        return Err(invalid());
    }
    stream
        .write_u32(u32::try_from(bytes.len()).map_err(|_| invalid())?)
        .await?;
    stream.write_all(&bytes).await
}
pub async fn write_control(
    stream: &mut (impl AsyncWrite + Unpin),
    frame: &impl Serialize,
) -> io::Result<()> {
    write_frame(stream, frame, crate::MAX_BROKER_CONTROL_FRAME_BYTES).await
}

#[cfg(test)]
#[path = "broker_wire_hegel_test.rs"]
mod properties;
#[cfg(test)]
#[path = "broker_wire_test.rs"]
mod tests;
