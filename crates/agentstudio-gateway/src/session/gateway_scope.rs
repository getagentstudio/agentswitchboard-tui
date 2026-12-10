//! Which sessions one gateway answers for (M11): the one session it was launched for, or every
//! session of one machine's endpoint.

use agentstudio_gateway_contract::session_contract::{EndpointRef, SessionRef};

/// The sessions one gateway may read, search and focus. A target outside it is refused before
/// any source is asked.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GatewayScope {
    /// One attached session (Stage 1's local gateway).
    Single(SessionRef),
    /// Every session of one machine's endpoint: the screen's tabs of that machine (M11).
    Endpoint(EndpointRef),
}

impl GatewayScope {
    /// True when `target` lies inside this gateway's scope.
    pub fn allows(&self, target: &SessionRef) -> bool {
        match self {
            Self::Single(allowed) => allowed == target,
            Self::Endpoint(endpoint) => &target.endpoint == endpoint,
        }
    }

    /// The endpoint whose sessions this gateway serves.
    pub fn endpoint(&self) -> &EndpointRef {
        match self {
            Self::Single(allowed) => &allowed.endpoint,
            Self::Endpoint(endpoint) => endpoint,
        }
    }
}

#[cfg(test)]
#[path = "gateway_scope_test.rs"]
mod tests;
