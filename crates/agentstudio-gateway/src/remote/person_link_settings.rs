#[cfg(feature = "staged-authority")]
pub use crate::desktop_central_transport::{
    SingleUseConfigBearerProvider, StagedLoopbackPersonLinkUrl as PersonLinkUrl,
};
use agentstudio_gateway_core::remote::person_link_settings as core_settings;
pub use agentstudio_gateway_core::remote::person_link_settings::{
    CredentialAcquisitionError, MAX_PERSON_BEARER_BYTES, PersonBearerToken, PersonLinkSettingError,
    PersonUpgradeCredentialProvider, UnconfiguredPersonProvider, UpgradeAttemptOutcome,
};
#[cfg(not(feature = "staged-authority"))]
pub use core_settings::PersonLinkUrl;
pub type PersonLinkSettings = core_settings::PersonLinkSettings<PersonLinkUrl>;
pub type PersonUpgradeCredential = core_settings::PersonUpgradeCredential<PersonLinkUrl>;
pub type CredentialFuture<'a> = core_settings::CredentialFuture<'a, PersonLinkUrl>;
