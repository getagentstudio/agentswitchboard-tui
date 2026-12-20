use crate::drive_types::DecisionKey;
use agentstudio_gateway_contract::session_contract::SessionRef;
use std::cmp::Ordering;

// SessionRef is an external wire type with equality but no ordering.
// Include every identity field, even for sessions sharing an endpoint name.
fn identity(target: &SessionRef) -> (&str, &str, &str) {
    (
        &target.endpoint.service_id,
        &target.endpoint.endpoint_id,
        &target.session_id,
    )
}
#[derive(Eq, PartialEq)]
pub(crate) struct SessionKey(pub SessionRef);
impl Ord for SessionKey {
    fn cmp(&self, other: &Self) -> Ordering {
        identity(&self.0).cmp(&identity(&other.0))
    }
}
impl PartialOrd for SessionKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for DecisionKey {
    fn cmp(&self, other: &Self) -> Ordering {
        identity(&self.target)
            .cmp(&identity(&other.target))
            .then_with(|| self.request_id.cmp(&other.request_id))
    }
}
impl PartialOrd for DecisionKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
