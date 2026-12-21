/// Security extension point. Only the staged desktop adapter can introduce loopback targets.
pub trait CentralEndpointTarget: Clone + Eq + std::fmt::Debug + Send + Sync + 'static {
    fn as_str(&self) -> &str;
    fn organization(&self) -> &fleet_identity_protocol::OrganizationId;
}
