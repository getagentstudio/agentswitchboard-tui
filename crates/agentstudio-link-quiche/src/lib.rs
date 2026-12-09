//! The link's two ends on stock tokio-quiche with BBR v2 (M8, M9; D2, D3).
//!
//! Both sides are written against one transport seam, `LinkTransport`
//! (G03-3), so the same gateway and daemon code runs on real QUIC sockets
//! (`quiche_app`, V8, V13) and on V6's simulated network. No fork of quiche
//! or tokio-quiche, public interfaces only, and no quinn.

pub mod clock;
pub mod controls;
pub mod daemon;
pub mod gateway;
pub mod outputs;
pub mod peers;
pub mod quiche_app;
pub mod scripted_peer;
pub mod settings;
pub mod transport;

pub use clock::{LinkClock, TokioLinkClock};
pub use controls::NegativeControls;
pub use daemon::{
    DaemonCommand, DaemonLink, DaemonStats, HistoryWrite, LIVE_LANE_BOUND_BYTES, PageFinish,
    ScriptedSource, SourceEvent, SourcePage,
};
pub use gateway::{
    GatewayCommand, GatewayLink, GatewayOutput, GatewayStats, HELD_FLOOR_REFUSALS_MAX,
    LocalWakePageRead,
};
pub use outputs::GatewayOutputs;
pub use peers::{
    DaemonHandle, DaemonServer, DaemonSide, GatewayHandle, GatewaySide, PeerError,
    TlsIdentityFiles, connect_gateway, start_daemon, write_tls_identity,
};
pub use quiche_app::{LinkQuicApp, LinkSide, QuicheTransport};
pub use settings::{
    BBR_V2, EffectiveQuicheConfigReceipt, LINK_ALPN, WindowProfile, link_quic_settings,
};
pub use transport::{LinkTransport, TransportError};
