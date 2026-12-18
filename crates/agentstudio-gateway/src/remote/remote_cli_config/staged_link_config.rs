//! Validation of file pins and synthetic credentials for staged builds.
use super::{
    CentralPersonLinkConfig, GatewayTicketSource, PeerRecordConfig, RemoteLinkConfigError,
    WorkspaceTicketText, checked_workspaces,
};
#[cfg(feature = "staged-authority")]
use super::{StagedPeerAuth, StagedPeerPolicy};
#[cfg(feature = "staged-authority")]
use crate::peer_auth::GatewayPeerAuth;
use crate::remote::person_link_settings::{PersonLinkSettings, PersonLinkUrl};
use agentstudio_link_core::{PeerIdentity, PeerIdentityAlgorithm, PeerIdentityRecord};
use agentstudio_link_wire::WorkspaceTicketBytes;
use base64::Engine as _;

#[cfg(feature = "staged-authority")]
pub(super) fn staged_policy(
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
fn person_settings(
    link: CentralPersonLinkConfig,
) -> Result<PersonLinkSettings, RemoteLinkConfigError> {
    use crate::remote::person_link_settings::{
        PersonUpgradeCredentialProvider, UnconfiguredPersonProvider,
    };
    let url = PersonLinkUrl::parse(&link.url)?;
    let provider: Box<dyn PersonUpgradeCredentialProvider> =
        match (link.bearer_token, link.bearer_file) {
            (None, None) => Box::new(UnconfiguredPersonProvider),
            #[cfg(feature = "staged-authority")]
            (Some(token), None) => {
                use crate::remote::person_link_settings::{
                    PersonBearerToken, PersonUpgradeCredential, SingleUseConfigBearerProvider,
                };
                let bearer =
                    PersonBearerToken::from_bytes(zeroize::Zeroizing::new(token.0.into_bytes()))?;
                Box::new(SingleUseConfigBearerProvider(Some(
                    PersonUpgradeCredential::new(url.clone(), bearer),
                )))
            }
            #[cfg(feature = "staged-bearer-file")]
            (None, Some(path)) if path.is_absolute() => Box::new(
                crate::remote::staged_bearer_file::RuntimeFileSingleUseBearerProvider(path),
            ),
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

pub(super) fn ticket_source(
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
            let workspace_ids = checked_workspaces(link.workspace_ids.take())?;
            Ok(GatewayTicketSource::CentralPersonLink {
                settings: person_settings(link)?,
                workspace_ids,
            })
        }
        _ => Err(RemoteLinkConfigError::TicketSourceAmbiguous),
    }
}

/// The record, checked the way the directory checks a feed row before it is taken.
pub(super) fn peer_record(
    config: &PeerRecordConfig,
) -> Result<PeerIdentityRecord, RemoteLinkConfigError> {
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
