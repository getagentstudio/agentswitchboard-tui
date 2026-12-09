//! The link's two ends on stock tokio-quiche with BBR v2 (M8, M9; D2, D3).
//!
//! Both sides are written against one transport seam, `LinkTransport`
//! (G03-3), so the same gateway and daemon code runs on real QUIC sockets
//! (`quiche_app`, V8, V13) and on V6's simulated network. No fork of quiche
//! or tokio-quiche, public interfaces only, and no quinn.

pub mod daemon_link;
pub mod gateway_link;
pub mod link_clock;
pub mod link_transport;
pub mod negative_controls;
pub mod output_queue;
pub mod quiche_app;
pub mod quiche_peers;
pub mod scripted_peer;
pub mod shim_messages;
pub mod transport_settings;

pub use daemon_link::{
    DaemonCommand, DaemonLink, DaemonStats, HistoryWrite, LIVE_LANE_BOUND_BYTES, PageFinish,
    ScriptedSource, SourceEvent, SourcePage,
};
pub use gateway_link::{GatewayLink, GatewayStats, HELD_FLOOR_REFUSALS_MAX, LocalWakePageRead};
pub use link_clock::{LinkClock, LinkSleep, TokioLinkClock};
pub use link_transport::{LinkTransport, TransportError};
pub use negative_controls::NegativeControls;
pub use output_queue::GatewayOutputs;
pub use quiche_app::{LinkQuicApp, LinkSide, QuicheTransport};
pub use quiche_peers::{
    DaemonHandle, DaemonServer, DaemonSide, GatewayHandle, GatewaySide, PeerError,
    TlsIdentityFiles, connect_gateway, start_daemon, write_tls_identity,
};
pub use shim_messages::{GatewayCommand, GatewayOutput};
pub use transport_settings::{
    BBR_V2, EffectiveQuicheConfigReceipt, LINK_ALPN, WindowProfile, link_quic_settings,
};
