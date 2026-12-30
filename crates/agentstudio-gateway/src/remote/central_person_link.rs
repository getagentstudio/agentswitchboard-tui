use super::person_link_settings::PersonLinkUrl;
pub use agentstudio_gateway_core::remote::central_person_link::{
    CALL_LIMIT, CONNECT_LIMIT, CREDENTIAL_ACQUIRE_LIMIT, DialStage, IssuedWorkspaceTicket,
    LINK_SUBPROTOCOL, PersonLinkError, TransportDialStage,
};
pub type CentralPersonLinkClient =
    agentstudio_gateway_core::remote::central_person_link::CentralPersonLinkClient<PersonLinkUrl>;
#[cfg(test)]
#[path = "central_person_link_test.rs"]
pub(crate) mod tests;

#[cfg(test)]
#[path = "credential_dial_test.rs"]
mod credential_tests;
