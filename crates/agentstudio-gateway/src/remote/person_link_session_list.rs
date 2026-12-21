pub use agentstudio_gateway_core::remote::person_link_session_list::MAX_SESSION_PAGES;
pub type PersonLinkSessionList =
    agentstudio_gateway_core::remote::person_link_session_list::PersonLinkSessionList<
        crate::remote::person_link_settings::PersonLinkUrl,
    >;
#[cfg(feature = "staged-authority")]
#[cfg(test)]
#[path = "person_link_session_list_test.rs"]
mod tests;
