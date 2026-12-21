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
pub trait CentralWebSocketTransport: Send + Sync + 'static {
    fn connect<'a>(
        &'a self,
        target_url: &'a str,
        protocol_header: Zeroizing<Vec<u8>>,
    ) -> BoxFuture<'a, Result<CentralUpgradeResponse, CentralTransportError>>;
}
