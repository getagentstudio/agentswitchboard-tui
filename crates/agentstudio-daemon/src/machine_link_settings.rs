//! Where the daemon reads Central's ticket authority feed and the credential it presents
//! there (`sessions/DEL-23`): Central's Machine-Link WebSocket,
//! `ws[s]://<host>/v1/organizations/<org>/link`, opened with `Authorization: Bearer
//! <machine token>` and no `Origin` (Central's link gate, `central_link_gate.rs`).
//!
//! Both are parsed where they enter. The token is a credential: its `Debug` names only its
//! length and nothing here prints it.

use std::fmt;

use hyper::Uri;

/// The longest machine token the daemon presents.
pub const MAX_MACHINE_TOKEN_BYTES: usize = 16_384;

/// Why a Machine-Link setting is refused. No variant carries the token.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MachineLinkSettingError {
    #[error("the Machine-Link URL is not ws:// or wss://<host>/v1/organizations/<org>/link")]
    UrlNotMachineLink,
    #[error("the machine token is empty, too long, or not visible ASCII without commas")]
    TokenNotBearer,
}

pub(crate) fn allowed_scheme(uri: &Uri) -> bool {
    match uri.scheme_str() {
        Some("wss") => true,
        #[cfg(feature = "staged-authority")]
        Some("ws") => uri.host().is_some_and(|host| {
            host.trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
        }),
        _ => false,
    }
}

/// Central's Machine-Link URL, checked.
#[derive(Clone, PartialEq, Eq)]
pub struct MachineLinkUrl(String);

impl MachineLinkUrl {
    pub fn parse(text: &str) -> Result<Self, MachineLinkSettingError> {
        let refused = MachineLinkSettingError::UrlNotMachineLink;
        let uri: Uri = text.parse().map_err(|_| refused)?;
        let scheme_ok = allowed_scheme(&uri) && !text.contains('#');
        let host_ok = uri.authority().is_some_and(|authority| {
            !authority.host().is_empty() && !authority.as_str().contains('@')
        });
        let organization = uri
            .path_and_query()
            .filter(|path| path.query().is_none())
            .and_then(|path| path.path().strip_prefix("/v1/organizations/"))
            .and_then(|rest| rest.strip_suffix("/link"))
            .filter(|organization| !organization.is_empty() && !organization.contains('/'));
        if scheme_ok && host_ok && organization.is_some() {
            Ok(Self(text.to_owned()))
        } else {
            Err(refused)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for MachineLinkUrl {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "MachineLinkUrl({})", self.0)
    }
}

/// The machine's bearer token for Central's Machine-Link.
#[derive(Clone, PartialEq, Eq)]
pub struct MachineBearerToken(String);

impl MachineBearerToken {
    /// Visible ASCII without commas: what Central's gate takes as one bearer value.
    pub fn parse(text: &str) -> Result<Self, MachineLinkSettingError> {
        let bearer = !text.is_empty()
            && text.len() <= MAX_MACHINE_TOKEN_BYTES
            && text
                .bytes()
                .all(|byte| byte.is_ascii_graphic() && byte != b',');
        if bearer {
            Ok(Self(text.to_owned()))
        } else {
            Err(MachineLinkSettingError::TokenNotBearer)
        }
    }

    /// The token itself, for the one header that carries it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for MachineBearerToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "MachineBearerToken(<{} bytes>)", self.0.len())
    }
}

/// Everything the daemon needs to read Central's feed for its own machine.
#[derive(Clone, Debug)]
pub struct MachineLinkSettings {
    pub url: MachineLinkUrl,
    pub machine_token: MachineBearerToken,
    /// This daemon's machine, as the feed names it.
    pub target_machine_id: workspace_ids::MachineId,
}

#[cfg(test)]
#[path = "machine_link_settings_test.rs"]
mod tests;
