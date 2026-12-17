//! Where the gateway calls Central for its reader and the credential it presents there
//! (`sessions/DEL-22`, `sessions/DEL-23`): Central's Person-Link WebSocket for the command
//! line, `ws[s]://<host>/v1/organizations/<org>/ws/cli`, opened with
//! `Sec-WebSocket-Protocol: switchboard.v1, bearer.<jwt>` and no `Authorization`, `DPoP` or
//! `Origin` (Central's link gate, `central_link_gate.rs`).
//!
//! Both are parsed where they enter, the way the gate reads them. The bearer is a credential:
//! its `Debug` names only its length and nothing here prints it.

use std::fmt;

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
        let scheme_ok = matches!(uri.scheme_str(), Some("ws" | "wss"));
        let host_ok = uri
            .authority()
            .is_some_and(|authority| !authority.host().is_empty());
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
#[derive(Clone, PartialEq, Eq)]
pub struct PersonBearerToken(String);

impl PersonBearerToken {
    pub fn parse(text: &str) -> Result<Self, PersonLinkSettingError> {
        let jwt = !text.is_empty()
            && text.len() <= MAX_PERSON_BEARER_BYTES
            && text
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
        if jwt {
            Ok(Self(text.to_owned()))
        } else {
            Err(PersonLinkSettingError::BearerNotJwt)
        }
    }

    /// The bearer itself, for the one header that carries it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for PersonBearerToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "PersonBearerToken(<{} bytes>)", self.0.len())
    }
}

/// Everything the gateway needs to call Central for its reader.
#[derive(Clone, Debug)]
pub struct PersonLinkSettings {
    pub url: PersonLinkUrl,
    pub bearer: PersonBearerToken,
}

#[cfg(test)]
#[path = "person_link_settings_test.rs"]
mod tests;
