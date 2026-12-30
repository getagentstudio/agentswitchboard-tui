#[cfg(any(test, feature = "fixture-broker"))]
pub mod fixture_broker;
pub mod hex_encoding;
pub mod peer_pop;
pub mod peer_transport;
pub use peer_transport::broker_socket_paths;
pub mod broker_wire;
pub mod enrollment_discovery;
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BrokerRole {
    Gateway,
    Daemon,
    RouterBroker,
}
pub const MAX_BROKER_CONTROL_FRAME_BYTES: usize = 65_536;
pub const MAX_BROKER_FEED_FRAME_BYTES: usize = 262_144;
pub const MAX_BINDINGS: usize = 16_384;
pub const MAX_BINDINGS_PER_CHUNK: usize = 256;
pub const LEASE_TTL_MS: u64 = 300_000;

pub struct SocketLimits {
    pub connections: usize,
    pub burst: u64,
    pub per_second: u64,
    pub deadline_ms: u64,
}
/// The Router ends its own mint after 15 s, so a client waits longer to hear that answer.
pub const MINT: SocketLimits = SocketLimits {
    connections: 8,
    burst: 10,
    per_second: 2,
    deadline_ms: 20_000,
};
pub const BROKER: SocketLimits = SocketLimits {
    connections: 16,
    burst: 16,
    per_second: 4,
    deadline_ms: 5000,
};
pub const MCP: SocketLimits = SocketLimits {
    connections: 32,
    burst: 32,
    per_second: 8,
    deadline_ms: 5000,
};

pub fn fresh_id(unix_ms: u64) -> uuid::Uuid {
    let nanos = u32::try_from(unix_ms % 1000).unwrap_or_default() * 1_000_000;
    uuid::Uuid::new_v7(uuid::Timestamp::from_unix(
        uuid::NoContext,
        unix_ms / 1000,
        nanos,
    ))
}

pub fn is_v7(id: uuid::Uuid) -> bool {
    id.get_version_num() == 7 && id.get_variant() == uuid::Variant::RFC4122
}
