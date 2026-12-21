use agentstudio_gateway_contract::session_list_wire::{SessionListReply, TitleFilter};
use futures_util::future::BoxFuture;
use tokio_util::sync::CancellationToken;
pub trait CentralSessionListSource: Send + Sync {
    /// The sessions Central lists for this gateway's reader, narrowed by `filter` on
    /// Central's side, or why not.
    fn list<'call>(
        &'call self,
        filter: Option<&'call TitleFilter>,
        cancellation: CancellationToken,
    ) -> BoxFuture<'call, Result<SessionListReply, CentralListError>>;
}

/// Central's session list path on the stand-in.
pub const CENTRAL_SESSION_LIST_PATH: &str = "/v1/sessions";
/// The largest list reply the gateway reads.
pub const MAX_SESSION_LIST_BYTES: usize = 1024 * 1024;

/// Why the list could not be read.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CentralListError {
    #[error("Central could not be reached: {0}")]
    Unreachable(String),
    #[error("Central answered HTTP {0}")]
    HttpStatus(u16),
    #[error("Central's list could not be read")]
    MalformedReply,
    #[error("the list read was cancelled")]
    Cancelled,
    #[error("Central refused the list call ({0})")]
    Refused(&'static str),
}
