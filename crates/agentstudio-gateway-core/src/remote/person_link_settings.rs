//! Where the gateway calls Central for its reader and the credential it presents there
//! (`sessions/DEL-22`, `sessions/DEL-23`): Central's Person-Link WebSocket for the command
//! line, `wss://<host>/v1/organizations/<org>/ws/cli`, opened with
//! `Sec-WebSocket-Protocol: switchboard.v1, bearer.<jwt>` and no `Authorization`, `DPoP` or
//! `Origin` (Central's link gate, `central_link_gate.rs`).
//!
//! Both are parsed where they enter, the way the gate reads them. The bearer is a credential:
//! its `Debug` names only its length and nothing here prints it.

use std::{
    collections::{HashSet, VecDeque},
    fmt,
    pin::Pin,
};
use zeroize::Zeroizing;

use crate::ports::central_endpoint::CentralEndpointTarget;
use fleet_identity_protocol::OrganizationId;

/// The longest bearer Central's gate reads.
pub const MAX_PERSON_BEARER_BYTES: usize = 16_384;

/// Why a Person-Link setting is refused. No variant carries the bearer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PersonLinkSettingError {
    #[error("the Person-Link URL is not wss://<host>/v1/organizations/<org>/ws/cli")]
    UrlNotPersonLink,
    #[error("the Person-Link URL's organization is not an organization id")]
    OrganizationNotId,
    #[error("the bearer token is empty, too long, or not compact JWT text")]
    BearerNotJwt,
}

/// Central's Person-Link URL for the command line, checked, with the organization it names.
#[derive(Clone, PartialEq, Eq)]
pub struct PersonLinkUrl {
    text: String,
    organization: OrganizationId,
}

impl PersonLinkUrl {
    pub fn parse(text: &str) -> Result<Self, PersonLinkSettingError> {
        let refused = PersonLinkSettingError::UrlNotPersonLink;
        let (authority, path) = text
            .strip_prefix("wss://")
            .and_then(|s| s.split_once('/'))
            .ok_or(refused)?;
        if text.contains(['#', '?']) || text.len() > 65534 {
            return Err(refused);
        }
        let port = if let Some(bracketed) = authority.strip_prefix('[') {
            let (ip, port) = bracketed.split_once(']').ok_or(refused)?;
            ip.parse::<std::net::Ipv6Addr>().map_err(|_| refused)?;
            port
        } else {
            let end = authority.find(':').unwrap_or(authority.len());
            let (host, port) = authority.split_at(end);
            if host.is_empty()
                || !host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-_~!$&'()*+,;=".contains(&b))
            {
                return Err(refused);
            }
            port
        };
        if !port.is_empty()
            && !port.strip_prefix(':').is_some_and(|value| {
                value.bytes().all(|b| b.is_ascii_digit()) && value.parse::<u16>().is_ok()
            })
        {
            return Err(refused);
        }
        let organization = path
            .strip_prefix("v1/organizations/")
            .and_then(|s| s.strip_suffix("/ws/cli"))
            .filter(|id| !id.is_empty() && !id.contains('/'))
            .ok_or(refused)?;
        let organization = OrganizationId::try_from(organization.to_owned())
            .map_err(|_| PersonLinkSettingError::OrganizationNotId)?;
        Ok(Self {
            text: text.to_owned(),
            organization,
        })
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// The organization every call names as its target.
    pub fn organization(&self) -> &OrganizationId {
        &self.organization
    }
}

impl CentralEndpointTarget for PersonLinkUrl {
    fn as_str(&self) -> &str {
        self.as_str()
    }
    fn organization(&self) -> &OrganizationId {
        self.organization()
    }
}
impl fmt::Debug for PersonLinkUrl {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "PersonLinkUrl({})", self.text)
    }
}

/// The reader's bearer for Central's Person-Link: compact JWT text, as the gate reads it
/// inside `bearer.<jwt>`.
pub struct PersonBearerToken(Zeroizing<Vec<u8>>);

impl PersonBearerToken {
    pub fn parse(text: &str) -> Result<Self, PersonLinkSettingError> {
        Self::from_bytes(Zeroizing::new(text.as_bytes().to_vec()))
    }
    pub fn from_bytes(bytes: Zeroizing<Vec<u8>>) -> Result<Self, PersonLinkSettingError> {
        if bytes.is_empty()
            || bytes.len() > MAX_PERSON_BEARER_BYTES
            || !bytes
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(PersonLinkSettingError::BearerNotJwt);
        }
        Ok(Self(bytes))
    }
    fn digest(&self) -> [u8; 64] {
        use sha2::{Digest, Sha512};
        Sha512::digest(&*self.0).into()
    }
    pub(crate) fn protocol_header_bytes(&self) -> Zeroizing<Vec<u8>> {
        let mut bytes = Zeroizing::new(Vec::with_capacity(32 + self.0.len()));
        bytes.extend_from_slice(b"switchboard.v1, bearer.");
        bytes.extend_from_slice(&self.0);
        bytes
    }
}
impl fmt::Debug for PersonBearerToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{} bytes>", self.0.len())
    }
}

pub struct PersonUpgradeCredential<T = PersonLinkUrl> {
    url: T,
    bearer: PersonBearerToken,
    digest: [u8; 64],
}
impl<T: Eq> PersonUpgradeCredential<T> {
    pub fn digest(&self) -> [u8; 64] {
        self.digest
    }
    pub fn new(url: T, bearer: PersonBearerToken) -> Self {
        let digest = bearer.digest();
        Self {
            url,
            bearer,
            digest,
        }
    }
    pub fn matches_url(&self, url: &T) -> bool {
        self.url == *url
    }
}
pub(crate) struct ReservedUpgradeCredential<T>(PersonUpgradeCredential<T>);
impl<T> ReservedUpgradeCredential<T> {
    pub(crate) fn into_parts(self) -> (T, PersonBearerToken) {
        (self.0.url, self.0.bearer)
    }
}
const MAX_SPENT_BEARER_DIGESTS: usize = 4096;
#[derive(Default)]
pub(crate) struct SpentBearerLedger {
    seen: HashSet<[u8; 64]>,
    order: VecDeque<[u8; 64]>,
}
impl SpentBearerLedger {
    pub(crate) fn contains(&self, digest: &[u8; 64]) -> bool {
        self.seen.contains(digest)
    }
    pub(crate) fn reserve_for_dial<T>(
        &mut self,
        cred: PersonUpgradeCredential<T>,
    ) -> Result<ReservedUpgradeCredential<T>, CredentialAcquisitionError> {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DialAttemptResult {
    Connected,
    RefusedStatus(u16),
    TransportError,
}

/// Only a successful connection starts a new interval for reporting a 503.
pub(crate) fn record_dial_outcome(
    reported_503: &mut bool,
    outcome: DialAttemptResult,
) -> UpgradeAttemptOutcome {
    match outcome {
        DialAttemptResult::Connected => {
            *reported_503 = false;
            UpgradeAttemptOutcome::LinkLost
        }
        DialAttemptResult::RefusedStatus(503) if *reported_503 => UpgradeAttemptOutcome::Initial,
        DialAttemptResult::RefusedStatus(503) => {
            *reported_503 = true;
            UpgradeAttemptOutcome::CentralUnavailable503
        }
        DialAttemptResult::RefusedStatus(status) => {
            UpgradeAttemptOutcome::UpgradeRefused { status }
        }
        DialAttemptResult::TransportError => UpgradeAttemptOutcome::TransportOrTimeout,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CredentialAcquisitionError {
    #[error("rate-limited")]
    RateLimited { retry_after_ms: u64 },
    #[error("waiting-for-fresh-credential")]
    WaitingForFreshCredential,
    #[error("already-spent")]
    AlreadySpent,
    #[error("login-required")]
    LoginRequired {
        marker_at_attempt: Option<uuid::Uuid>,
    },
    #[error("login-pause-superseded")]
    LoginPauseSuperseded,
    #[error("provider-unavailable")]
    ProviderUnavailable,
    #[error("target-mismatch")]
    TargetMismatch,
    #[error("provider-closed")]
    ProviderClosed,
}

pub type CredentialFuture<'a, T = PersonLinkUrl> = Pin<
    Box<
        dyn Future<Output = Result<PersonUpgradeCredential<T>, CredentialAcquisitionError>>
            + Send
            + 'a,
    >,
>;
pub trait PersonUpgradeCredentialProvider<T = PersonLinkUrl>: Send {
    fn acquire<'a>(
        &'a mut self,
        url: &'a T,
        previous: UpgradeAttemptOutcome,
    ) -> CredentialFuture<'a, T>;
    fn acquire_with_permit<'a>(
        &'a mut self,
        url: &'a T,
        previous: UpgradeAttemptOutcome,
        _permit: super::login_pause::BrokerDialPermit,
    ) -> CredentialFuture<'a, T> {
        self.acquire(url, previous)
    }
    fn configured_digest(&self) -> Option<[u8; 64]> {
        None
    }
}
pub struct UnconfiguredPersonProvider;
impl<T: CentralEndpointTarget> PersonUpgradeCredentialProvider<T> for UnconfiguredPersonProvider {
    fn acquire<'a>(&'a mut self, _: &'a T, _: UpgradeAttemptOutcome) -> CredentialFuture<'a, T> {
        Box::pin(async { Err(CredentialAcquisitionError::WaitingForFreshCredential) })
    }
}
pub struct PersonLinkSettings<T = PersonLinkUrl> {
    pub url: T,
    pub provider: Box<dyn PersonUpgradeCredentialProvider<T>>,
}
impl<T: fmt::Debug> fmt::Debug for PersonLinkSettings<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PersonLinkSettings")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
#[path = "person_link_settings_test.rs"]
mod tests;

#[cfg(test)]
#[path = "spent_bearer_hegel_test.rs"]
mod hegel_tests;
