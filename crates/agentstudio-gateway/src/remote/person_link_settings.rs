//! Where the gateway calls Central for its reader and the credential it presents there
//! (`sessions/DEL-22`, `sessions/DEL-23`): Central's Person-Link WebSocket for the command
//! line, `ws[s]://<host>/v1/organizations/<org>/ws/cli`, opened with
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

use fleet_identity_protocol::OrganizationId;
use hyper::Uri;

/// The longest bearer Central's gate reads.
pub const MAX_PERSON_BEARER_BYTES: usize = 16_384;

/// Why a Person-Link setting is refused. No variant carries the bearer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PersonLinkSettingError {
    #[error("the Person-Link URL is not ws:// or wss://<host>/v1/organizations/<org>/ws/cli")]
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
        let uri: Uri = text.parse().map_err(|_| refused)?;
        let scheme_ok = match uri.scheme_str() {
            Some("wss") => true,
            #[cfg(feature = "staged-authority")]
            Some("ws") => uri.host().is_some_and(|host| {
                host.trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
            }),
            _ => false,
        };
        let host_ok = uri.authority().is_some_and(|a| {
            !a.host().is_empty()
                && !a.as_str().contains('@')
                && a.as_str()
                    .strip_prefix(a.host())
                    .is_some_and(|port| port.is_empty() || a.port_u16().is_some())
        });
        if text.contains(['#', '?']) || !text.ends_with(uri.path()) {
            return Err(refused);
        }
        let organization = uri
            .path_and_query()
            .filter(|path| path.query().is_none())
            .and_then(|path| path.path().strip_prefix("/v1/organizations/"))
            .and_then(|rest| rest.strip_suffix("/ws/cli"))
            .filter(|organization| !organization.is_empty() && !organization.contains('/'));
        let (true, true, Some(organization)) = (scheme_ok, host_ok, organization) else {
            return Err(refused);
        };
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
    pub(super) fn from_bytes(bytes: Zeroizing<Vec<u8>>) -> Result<Self, PersonLinkSettingError> {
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
    fn digest(&self) -> [u8; 32] {
        let mut digest = [0; 32];
        digest.copy_from_slice(
            aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &self.0).as_ref(),
        );
        digest
    }
    pub(crate) fn protocol_header(
        self,
    ) -> Result<hyper::header::HeaderValue, hyper::header::InvalidHeaderValue> {
        let mut bytes = Zeroizing::new(Vec::with_capacity(32 + self.0.len()));
        bytes.extend_from_slice(b"switchboard.v1, bearer.");
        bytes.extend_from_slice(&self.0);
        let mut value = hyper::header::HeaderValue::from_bytes(&bytes)?;
        value.set_sensitive(true);
        Ok(value)
    }
}
impl fmt::Debug for PersonBearerToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{} bytes>", self.0.len())
    }
}

pub struct PersonUpgradeCredential {
    url: PersonLinkUrl,
    bearer: PersonBearerToken,
    digest: [u8; 32],
}
impl PersonUpgradeCredential {
    pub fn new(url: PersonLinkUrl, bearer: PersonBearerToken) -> Self {
        let digest = bearer.digest();
        Self {
            url,
            bearer,
            digest,
        }
    }
    pub fn matches_url(&self, url: &PersonLinkUrl) -> bool {
        self.url == *url
    }
}
pub(crate) struct ReservedUpgradeCredential(PersonUpgradeCredential);
impl ReservedUpgradeCredential {
    pub(crate) fn into_parts(self) -> (PersonLinkUrl, PersonBearerToken) {
        (self.0.url, self.0.bearer)
    }
}
const MAX_SPENT_BEARER_DIGESTS: usize = 4096;
#[derive(Default)]
pub(crate) struct SpentBearerLedger {
    seen: HashSet<[u8; 32]>,
    order: VecDeque<[u8; 32]>,
}
impl SpentBearerLedger {
    pub(crate) fn contains(&self, digest: &[u8; 32]) -> bool {
        self.seen.contains(digest)
    }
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
    LoginRequired,
    #[error("provider-unavailable")]
    ProviderUnavailable,
    #[error("target-mismatch")]
    TargetMismatch,
    #[error("provider-closed")]
    ProviderClosed,
}

pub type CredentialFuture<'a> = Pin<
    Box<
        dyn Future<Output = Result<PersonUpgradeCredential, CredentialAcquisitionError>>
            + Send
            + 'a,
    >,
>;
pub trait PersonUpgradeCredentialProvider: Send {
    fn acquire<'a>(
        &'a mut self,
        url: &'a PersonLinkUrl,
        previous: UpgradeAttemptOutcome,
    ) -> CredentialFuture<'a>;
    fn configured_digest(&self) -> Option<[u8; 32]> {
        None
    }
}
pub struct UnconfiguredPersonProvider;
impl PersonUpgradeCredentialProvider for UnconfiguredPersonProvider {
    fn acquire<'a>(
        &'a mut self,
        _: &'a PersonLinkUrl,
        _: UpgradeAttemptOutcome,
    ) -> CredentialFuture<'a> {
        Box::pin(async { Err(CredentialAcquisitionError::WaitingForFreshCredential) })
    }
}
#[cfg(feature = "staged-authority")]
pub struct SingleUseConfigBearerProvider(pub Option<PersonUpgradeCredential>);
#[cfg(feature = "staged-authority")]
impl PersonUpgradeCredentialProvider for SingleUseConfigBearerProvider {
    fn acquire<'a>(
        &'a mut self,
        _: &'a PersonLinkUrl,
        _: UpgradeAttemptOutcome,
    ) -> CredentialFuture<'a> {
        Box::pin(async {
            self.0
                .take()
                .ok_or(CredentialAcquisitionError::WaitingForFreshCredential)
        })
    }
    fn configured_digest(&self) -> Option<[u8; 32]> {
        self.0.as_ref().map(|cred| cred.digest)
    }
}

pub struct PersonLinkSettings {
    pub url: PersonLinkUrl,
    pub provider: Box<dyn PersonUpgradeCredentialProvider>,
}
impl fmt::Debug for PersonLinkSettings {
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
