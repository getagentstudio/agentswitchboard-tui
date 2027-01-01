pub use agentstudio_gateway_core::remote::person_link_ticket_refresh::{
    MAX_REFRESH_LEAD, RETRY_AFTER, RenewalRole, TicketScope, keep_ticket_fresh,
    next_refresh_due_unix_ms, refresh_due_unix_ms,
};
#[cfg(test)]
#[path = "person_link_ticket_refresh_test.rs"]
mod tests;

#[cfg(test)]
#[path = "person_link_ticket_refresh_pause_test.rs"]
mod pause_tests;
