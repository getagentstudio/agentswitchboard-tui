//! Validated Person-Link target and single-use upgrade material. Only the dialer
//! records spends, including failed or cancelled handshakes.
use crate::machine_link_settings::allowed_scheme;
use aws_lc_rs::digest::{SHA256, digest};
use hyper::Uri;
use std::collections::{HashSet, VecDeque};
use std::fmt;
use workspace_capability_ticket::PersonId;
use zeroize::Zeroizing;

pub const MAX_PERSON_BEARER_BYTES: usize = 16_384;
const MAX_SPENT_BEARER_DIGESTS: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersonAuthorityUrl(String);

#[derive(Debug, thiserror::Error)]
#[error("invalid Person-Link URL or organization")]
pub struct InvalidPersonUrl;

impl PersonAuthorityUrl {
    pub fn parse(text: &str, organization: uuid::Uuid) -> Result<Self, InvalidPersonUrl> {
        let uri: Uri = text.parse().map_err(|_| InvalidPersonUrl)?;
        let host = uri.authority().ok_or(InvalidPersonUrl)?;
        let path = format!("/v1/organizations/{organization}/ws/cli");
        if !allowed_scheme(&uri)
            || host.host().is_empty()
            || host.as_str().contains('@')
            || text.contains(['#', '?'])
            || uri.path() != path
            || !text.ends_with(&path)
            || host
                .as_str()
                .strip_prefix(host.host())
                .is_none_or(|port| !port.is_empty() && host.port_u16().is_none())
        {
            return Err(InvalidPersonUrl);
        }
        Ok(Self(text.to_owned()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersonAuthoritySettings {
    pub url: PersonAuthorityUrl,
    pub person_id: PersonId,
    pub target_machine_id: workspace_ids::MachineId,
    #[cfg(feature = "staged-bearer-file")]
    pub bearer_file: Option<std::path::PathBuf>,
}

/// Zeroizes the original allocation. HTTP and WebSocket transport copies have
/// their own lifetimes and are outside that guarantee.
pub struct PersonBearerToken(Zeroizing<Vec<u8>>);
impl fmt::Debug for PersonBearerToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{} bytes>", self.0.len())
    }
}

pub struct PersonUpgradeCredential {
    target: PersonAuthoritySettings,
    bearer: PersonBearerToken,
    digest: [u8; 32],
}
impl PersonUpgradeCredential {
    pub fn read(
        target: &PersonAuthoritySettings,
        reader: impl std::io::Read,
    ) -> Result<Self, CredentialAcquisitionError> {
        let mut buffer = Zeroizing::new(vec![0; MAX_PERSON_BEARER_BYTES + 2]);
        let mut count = 0;
        let mut reader = reader;
        while let Some(remaining) = buffer.get_mut(count..) {
            if remaining.is_empty() {
                break;
            }
            let n = reader
                .read(remaining)
                .map_err(|_| CredentialAcquisitionError::ProviderUnavailable)?;
            if n == 0 {
                break;
            }
            count += n;
        }
        if count == buffer.len() {
            let mut extra = Zeroizing::new([0_u8; 1]);
            if reader
                .read(extra.as_mut())
                .map_err(|_| CredentialAcquisitionError::ProviderUnavailable)?
                != 0
            {
                return Err(CredentialAcquisitionError::WaitingForFreshCredential);
            }
        }
        buffer.truncate(count);
        if buffer.last() == Some(&b'\n') {
            buffer.pop();
            if buffer.last() == Some(&b'\r') {
                buffer.pop();
            }
        }
        if buffer.is_empty()
            || buffer.len() > MAX_PERSON_BEARER_BYTES
            || !buffer
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        {
            return Err(CredentialAcquisitionError::WaitingForFreshCredential);
        }
        let digest = digest(&SHA256, &buffer)
            .as_ref()
            .try_into()
            .map_err(|_| CredentialAcquisitionError::ProviderUnavailable)?;
        Ok(Self {
            target: target.clone(),
            bearer: PersonBearerToken(buffer),
            digest,
        })
    }
    pub(crate) fn matches_target(&self, target: &PersonAuthoritySettings) -> bool {
        self.target == *target
    }
}

pub(crate) struct ReservedUpgradeCredential(PersonUpgradeCredential);
impl ReservedUpgradeCredential {
    pub(crate) fn into_parts(self) -> (PersonAuthorityUrl, PersonBearerToken) {
        (self.0.target.url, self.0.bearer)
    }
}
impl PersonBearerToken {
    pub(crate) fn protocol_header(
        &self,
    ) -> Result<hyper::header::HeaderValue, hyper::header::InvalidHeaderValue> {
        let mut bytes = Zeroizing::new(Vec::with_capacity(32 + self.0.len()));
        bytes.extend_from_slice(b"switchboard.v1, bearer.");
        bytes.extend_from_slice(&self.0);
        let mut value = hyper::header::HeaderValue::from_bytes(&bytes)?;
        value.set_sensitive(true);
        Ok(value)
    }
}

#[derive(Default)]
pub(crate) struct SpentBearerLedger {
    seen: HashSet<[u8; 32]>,
    order: VecDeque<[u8; 32]>,
}
impl SpentBearerLedger {
    pub(crate) fn reserve_for_dial(
        &mut self,
        cred: PersonUpgradeCredential,
    ) -> Result<ReservedUpgradeCredential, CredentialAcquisitionError> {
        if !self.seen.insert(cred.digest) {
            return Err(CredentialAcquisitionError::AlreadySpent);
        }
        if self.order.len() == MAX_SPENT_BEARER_DIGESTS
            && let Some(old) = self.order.pop_front()
        {
            self.seen.remove(&old);
        }
        self.order.push_back(cred.digest);
        Ok(ReservedUpgradeCredential(cred))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpgradeAttemptOutcome {
    Initial,
    TransportOrTimeout,
    CentralUnavailable503,
    UpgradeRefused { status: u16 },
    LinkLost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CredentialAcquisitionError {
    #[error("waiting-for-fresh-credential")]
    WaitingForFreshCredential,
    #[error("already-spent")]
    AlreadySpent,
    #[error("login-required")]
    LoginRequired,
    #[error("provider-unavailable")]
    ProviderUnavailable,
    #[error("target-mismatch")]
    TargetMismatch,
    #[error("provider-closed")]
    ProviderClosed,
}

pub trait PersonUpgradeCredentialProvider: Send {
    fn acquire(
        &mut self,
        target: &PersonAuthoritySettings,
        previous_outcome: UpgradeAttemptOutcome,
    ) -> impl Future<Output = Result<PersonUpgradeCredential, CredentialAcquisitionError>> + Send;
}

pub struct UnconfiguredProvider;
impl PersonUpgradeCredentialProvider for UnconfiguredProvider {
    async fn acquire(
        &mut self,
        _: &PersonAuthoritySettings,
        _: UpgradeAttemptOutcome,
    ) -> Result<PersonUpgradeCredential, CredentialAcquisitionError> {
        Err(CredentialAcquisitionError::WaitingForFreshCredential)
    }
}

/// Synthetic fixtures only. No file bearer is accepted in production.
#[cfg(feature = "staged-bearer-file")]
pub struct RuntimeFileSingleUseBearerProvider;

#[cfg(feature = "staged-bearer-file")]
impl RuntimeFileSingleUseBearerProvider {
    fn private_to_user(owner: u32, mode: rustix::fs::RawMode) -> bool {
        owner == rustix::process::geteuid().as_raw() && mode & 0o077 == 0
    }
    fn read_once(
        target: &PersonAuthoritySettings,
    ) -> Result<PersonUpgradeCredential, CredentialAcquisitionError> {
        use crate::anchored_parent::anchored_parent;
        use CredentialAcquisitionError::{ProviderUnavailable, WaitingForFreshCredential};
        use rustix::fs::{FileType, Mode, OFlags, fstat, openat};
        let path = target
            .bearer_file
            .as_deref()
            .ok_or(WaitingForFreshCredential)?;
        let (directory, name) = anchored_parent(path).map_err(|_| ProviderUnavailable)?;
        let parent = fstat(&directory).map_err(|_| ProviderUnavailable)?;

        if !FileType::from_raw_mode(parent.st_mode).is_dir()
            || !Self::private_to_user(parent.st_uid, parent.st_mode)
        {
            return Err(ProviderUnavailable);
        }
        let flags = OFlags::RDWR | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let fd = openat(&directory, name, flags, Mode::empty()).map_err(|error| {
            if error == rustix::io::Errno::NOENT {
                WaitingForFreshCredential
            } else {
                ProviderUnavailable
            }
        })?;
        let meta = fstat(&fd).map_err(|_| ProviderUnavailable)?;
        if !FileType::from_raw_mode(meta.st_mode).is_file()
            || meta.st_nlink != 1
            || !Self::private_to_user(meta.st_uid, meta.st_mode)
        {
            return Err(ProviderUnavailable);
        }
        let file = std::fs::File::from(fd);
        let credential = PersonUpgradeCredential::read(target, &file);
        file.set_len(0)
            .and_then(|()| file.sync_data())
            .map_err(|_| ProviderUnavailable)?;
        credential
    }
}

#[cfg(feature = "staged-bearer-file")]
impl PersonUpgradeCredentialProvider for RuntimeFileSingleUseBearerProvider {
    async fn acquire(
        &mut self,
        target: &PersonAuthoritySettings,
        _: UpgradeAttemptOutcome,
    ) -> Result<PersonUpgradeCredential, CredentialAcquisitionError> {
        let target = target.clone();
        tokio::task::spawn_blocking(move || Self::read_once(&target))
            .await
            .map_err(|_| CredentialAcquisitionError::ProviderUnavailable)?
    }
}

#[cfg(test)]
#[path = "person_authority_settings_test.rs"]
pub(crate) mod tests;
