//! The public tokio-quiche settings the link uses, and the receipt recorded
//! with every run (R31: BBR v2 through public settings, recorded).
//!
//! M3's windows are fixed: each initial window equals its maximum, so
//! quiche's autotuning can never grow them (A6). BBR v2 is quiche's
//! `bbr2_gcongestion`, selected by name through the public settings; it
//! needs no cargo feature and no fork (D2, D3).

use std::time::Duration;

use agentstudio_link_wire::wire_limits::{
    CONNECTION_WINDOW_BYTES, CONTROL_RESERVE_FLOOR_BYTES, INITIAL_BIDI_STREAMS, PAGE_READING_SLOTS,
    STREAM_WINDOW_BYTES,
};
use tokio_quiche::settings::QuicSettings;

/// The application protocol both ends must agree on.
pub const LINK_ALPN: &[u8] = b"agentstudio-link/1";
/// quiche's BBR v2 congestion controller, by its public name.
pub const BBR_V2: &str = "bbr2_gcongestion";
/// Idle timeout: a silent peer is noticed and the connection treated as lost.
pub const LINK_IDLE_TIMEOUT: Duration = Duration::from_secs(10);

/// The window matrix the real-socket runs record (round 22, V8, V13).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowProfile {
    /// The product: 64 KiB per stream, 1 MiB per connection.
    Narrow,
    /// A wider stream window under the same connection window.
    Wide,
    /// A connection window so small that history, live text and control
    /// share it; this is the deliberately weakened stock reserve (V13).
    TightShared,
}

impl WindowProfile {
    pub fn stream_window_bytes(self) -> u64 {
        match self {
            Self::Narrow | Self::TightShared => STREAM_WINDOW_BYTES,
            Self::Wide => 4 * STREAM_WINDOW_BYTES,
        }
    }

    pub fn connection_window_bytes(self) -> u64 {
        match self {
            Self::Narrow | Self::Wide => CONNECTION_WINDOW_BYTES,
            // Exactly the unread page streams: nothing is left over for
            // control or live text while pages are stalled.
            Self::TightShared => PAGE_READING_SLOTS as u64 * STREAM_WINDOW_BYTES,
        }
    }

    /// The reserve the limits leave for control and live text (A21):
    /// W/2 - P, where P is three unread page streams and a closing follow.
    pub fn control_reserve_bytes(self) -> i64 {
        let unread = (PAGE_READING_SLOTS as u64 + 1) * self.stream_window_bytes();
        // Both are a few MiB at most, far inside i64.
        let half_window = i64::try_from(self.connection_window_bytes() / 2).unwrap_or(i64::MAX);
        half_window.saturating_sub(i64::try_from(unread).unwrap_or(i64::MAX))
    }
}

/// What a run actually set, read back from the settings handed to
/// tokio-quiche, so the run can be recorded and checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectiveQuicheConfigReceipt {
    pub tokio_quiche_version: &'static str,
    pub profile: WindowProfile,
    pub cc_algorithm: String,
    pub alpn: Vec<Vec<u8>>,
    pub initial_max_data: u64,
    pub max_connection_window: u64,
    pub initial_max_stream_data_bidi_local: u64,
    pub initial_max_stream_data_bidi_remote: u64,
    pub max_stream_window: u64,
    pub initial_max_streams_bidi: u64,
    pub initial_max_streams_uni: u64,
    pub max_idle_timeout: Option<Duration>,
    pub control_reserve_bytes: i64,
    pub enable_dgram: bool,
}

impl EffectiveQuicheConfigReceipt {
    pub fn read(profile: WindowProfile, settings: &QuicSettings) -> Self {
        Self {
            tokio_quiche_version: "0.23.0",
            profile,
            cc_algorithm: settings.cc_algorithm.clone(),
            alpn: settings.alpn.clone(),
            initial_max_data: settings.initial_max_data,
            max_connection_window: settings.max_connection_window,
            initial_max_stream_data_bidi_local: settings.initial_max_stream_data_bidi_local,
            initial_max_stream_data_bidi_remote: settings.initial_max_stream_data_bidi_remote,
            max_stream_window: settings.max_stream_window,
            initial_max_streams_bidi: settings.initial_max_streams_bidi,
            initial_max_streams_uni: settings.initial_max_streams_uni,
            max_idle_timeout: settings.max_idle_timeout,
            control_reserve_bytes: profile.control_reserve_bytes(),
            enable_dgram: settings.enable_dgram,
        }
    }

    /// True when this run used BBR v2 with fixed windows.
    pub fn is_bbr_v2_with_fixed_windows(&self) -> bool {
        self.cc_algorithm == BBR_V2
            && self.initial_max_data == self.max_connection_window
            && self.initial_max_stream_data_bidi_local == self.max_stream_window
            && self.initial_max_stream_data_bidi_remote == self.max_stream_window
    }

    /// One line for run logs.
    pub fn summary(&self) -> String {
        format!(
            "tokio-quiche {} profile={:?} cc={} conn_window={} stream_window={} bidi_streams={} \
             idle_timeout={:?} control_reserve={}",
            self.tokio_quiche_version,
            self.profile,
            self.cc_algorithm,
            self.max_connection_window,
            self.max_stream_window,
            self.initial_max_streams_bidi,
            self.max_idle_timeout,
            self.control_reserve_bytes,
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkEndpointRole {
    DaemonListener { bind: std::net::SocketAddr },
    GatewayDialer,
}

/// The link's settings for one window profile. Both ends use the same
/// settings; the gateway's receive windows bound what comes down, the
/// daemon's bound what goes up.
pub fn link_quic_settings(profile: WindowProfile, role: LinkEndpointRole) -> QuicSettings {
    let mut settings = QuicSettings::default();
    settings.alpn = vec![LINK_ALPN.to_vec()];
    settings.cc_algorithm = BBR_V2.to_owned();
    settings.enable_dgram = false;
    settings.initial_max_data = profile.connection_window_bytes();
    settings.max_connection_window = profile.connection_window_bytes();
    settings.initial_max_stream_data_bidi_local = profile.stream_window_bytes();
    settings.initial_max_stream_data_bidi_remote = profile.stream_window_bytes();
    settings.initial_max_stream_data_uni = 0;
    settings.max_stream_window = profile.stream_window_bytes();
    settings.initial_max_streams_bidi = INITIAL_BIDI_STREAMS;
    settings.initial_max_streams_uni = 0;
    settings.max_idle_timeout = Some(LINK_IDLE_TIMEOUT);
    settings.disable_client_ip_validation =
        matches!(role,LinkEndpointRole::DaemonListener{bind} if bind.ip().is_loopback());
    settings.enable_early_data = false;
    settings.handshake_timeout = Some(Duration::from_secs(5));
    settings.listen_backlog = 64;
    settings.keylog_file = None;
    settings.qlog_dir = None;
    settings
}

/// The reserve floor the product profile must keep (A21).
pub const PRODUCT_RESERVE_FLOOR_BYTES: u64 = CONTROL_RESERVE_FLOOR_BYTES;

#[cfg(test)]
#[path = "transport_settings_test.rs"]
mod transport_settings_test;
