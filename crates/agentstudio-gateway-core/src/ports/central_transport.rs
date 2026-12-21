use core::fmt;
use core::sync::atomic::{AtomicU8, Ordering};
use futures_util::future::BoxFuture;
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CentralSocketError {
    #[error("Central closed the link")]
    Closed,
    #[error("the link failed")]
    Transport,
}

pub struct CentralUpgradeResponse {
    pub status_code: u16,
    pub subprotocol_headers: Vec<Vec<u8>>,
    pub socket: Box<dyn CentralTextSocket>,
}
#[derive(Debug)]
pub enum CentralTransportError {
    RequestRefused,
    HttpStatus(u16),
    SubprotocolProtocolError,
    Unreachable,
}
pub trait CentralTextSocket: Send {
    fn send_text(&mut self, text: String) -> BoxFuture<'_, Result<(), CentralSocketError>>;
    fn recv_text(&mut self) -> BoxFuture<'_, Result<String, CentralSocketError>>;
}
/// Only the credential owner can start a dial. The transport reports what it awaits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportDialStage {
    DnsResolve,
    TcpConnect,
    TlsHandshake,
    WebSocketUpgrade,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialStage {
    AcquireCredential,
    DnsResolve,
    TcpConnect,
    TlsHandshake,
    WebSocketUpgrade,
}

impl fmt::Display for DialStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::AcquireCredential => "acquire-credential",
            Self::DnsResolve => "dns-resolve",
            Self::TcpConnect => "tcp-connect",
            Self::TlsHandshake => "tls-handshake",
            Self::WebSocketUpgrade => "websocket-upgrade",
        })
    }
}

pub struct DialStageSlot(AtomicU8);

impl DialStageSlot {
    pub(crate) const fn new_acquire() -> Self {
        Self(AtomicU8::new(0))
    }

    const fn encode(stage: TransportDialStage) -> u8 {
        match stage {
            TransportDialStage::DnsResolve => 1,
            TransportDialStage::TcpConnect => 2,
            TransportDialStage::TlsHandshake => 3,
            TransportDialStage::WebSocketUpgrade => 4,
        }
    }

    const fn decode(value: u8) -> DialStage {
        match value {
            1 => DialStage::DnsResolve,
            2 => DialStage::TcpConnect,
            3 => DialStage::TlsHandshake,
            4 => DialStage::WebSocketUpgrade,
            0 | 5..=u8::MAX => DialStage::AcquireCredential,
        }
    }

    pub fn record_transport_stage(&self, stage: TransportDialStage) {
        self.0.store(Self::encode(stage), Ordering::Release);
    }

    pub fn current(&self) -> DialStage {
        Self::decode(self.0.load(Ordering::Acquire))
    }
}

pub trait CentralWebSocketTransport: Send + Sync + 'static {
    fn connect<'a>(
        &'a self,
        target_url: &'a str,
        protocol_header: Zeroizing<Vec<u8>>,
        stage: &'a DialStageSlot,
    ) -> BoxFuture<'a, Result<CentralUpgradeResponse, CentralTransportError>>;
}

#[cfg(test)]
#[path = "central_transport_test.rs"]
mod tests;
