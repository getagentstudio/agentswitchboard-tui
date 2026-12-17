//! The link's two ends on stock tokio-quiche with BBR v2 (M8, M9; D2, D3).
//!
//! Both sides are written against one transport seam, `LinkTransport`
//! (G03-3), so the same gateway and daemon code runs on real QUIC sockets
//! (`quiche_app`, V8, V13) and on V6's simulated network. No fork of quiche
//! or tokio-quiche, public interfaces only, and no quinn.

#[cfg(capture_keylogs)]
compile_error!("TLS key logging is prohibited");

pub mod daemon_authority;
pub mod daemon_commands;
pub mod daemon_link;
pub mod daemon_link_stats;
pub mod daemon_source;
pub mod gateway_link;
pub mod introduced_dial;
pub mod link_clock;
pub mod link_transport;
pub mod ml_dsa_identity;
pub mod negative_controls;
pub mod output_queue;
pub mod peer_directory_feed;
pub mod peer_errors;
pub mod quiche_app;
pub mod quiche_peers;
pub mod scripted_peer;
pub mod shim_messages;
#[cfg(any(test, feature = "test-support"))]
pub mod tls_identity_files;
pub mod tls_pin_hook;
pub mod transport_settings;

pub use daemon_authority::DaemonAuthority;
pub use daemon_link::{
    DaemonCommand, DaemonLink, FollowKey, LIVE_LANE_BOUND_BYTES, LinkSerial, ReadKey,
    ScriptedSource, SourceEvent, SourcePage,
};
pub use daemon_link_stats::{DaemonStats, HistoryWrite, PageFinish};
pub use daemon_source::{CommandAnswer, CommandKey};
pub use gateway_link::{COMMAND_SENDS_HELD_MAX, command_stream_urgency};
pub use gateway_link::{GatewayLink, GatewayStats, HELD_FLOOR_REFUSALS_MAX, LocalWakePageRead};
pub use introduced_dial::{IntroducedDial, connect_gateway_introduced};
pub use link_clock::{
    LinkClock, LinkSleep, ManualLinkClock, SystemLinkClock, TokioLinkClock, UNREAD_UNIX_ORIGIN_MS,
    instant_at_unix_ms,
};
pub use link_transport::{LinkTransport, TransportError};
pub use ml_dsa_identity::{MlDsa65DaemonIdentity, verify_ml_dsa_65_ticket};
pub use negative_controls::NegativeControls;
pub use output_queue::GatewayOutputs;
pub use peer_directory_feed::PeerDirectory;
pub use peer_errors::PeerError;
pub use quiche_app::{LinkQuicApp, LinkSide, QuicheTransport};
#[cfg(any(test, feature = "test-support"))]
pub use quiche_peers::connect_gateway;
pub use quiche_peers::{
    DaemonHandle, DaemonServer, DaemonSide, GatewayHandle, GatewaySide,
    MAX_ACTIVE_QUIC_CONNECTIONS, start_daemon,
};
pub use shim_messages::{CommandStreamFailure, GatewayCommand, GatewayOutput};
#[cfg(any(test, feature = "test-support"))]
pub use tls_identity_files::{TlsIdentityFiles, write_tls_identity};
pub use tls_pin_hook::{
    HandshakeProof, IntroductionGate, KeyDigest, PinVerdict, PinVerifierHook, PresentationRefusal,
    X25519_MLKEM768_GROUP, key_digest, verify_post_handshake_presentation_gate,
};
pub use transport_settings::{
    BBR_V2, EffectiveQuicheConfigReceipt, LINK_ALPN, LinkEndpointRole, WindowProfile,
    link_quic_settings,
};
