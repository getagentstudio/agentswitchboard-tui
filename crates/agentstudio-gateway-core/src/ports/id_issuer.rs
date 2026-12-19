pub trait CorrelationIdIssuer: Send + Sync + 'static {
    fn next_correlation_id(&self, now_unix_ms: u64) -> central_link_protocol::CorrelationId;
}
