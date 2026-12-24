use agentstudio_gateway_contract::local_gateway_wire::RequestId;
#[derive(Debug)]
pub enum GatewayDiagnostic {
    Dispatch {
        tool: String,
        request: RequestId,
        detail: String,
    },
    ApprovalDecided {
        request: RequestId,
        outcome: &'static str,
    },
    ObservationOpen(RequestId),
    ObservationClose(RequestId),
    ObservationRefused {
        request: RequestId,
        reason: String,
    },
    NoPeer,
    Reconnected(u64),
    DialRefused(String),
    TicketRefused(String),
    RefreshSent,
    RefreshRefused(String),
    /// A reload described another gateway and changed nothing.
    ReloadRefused(String),
}
pub trait DiagnosticSink: Send + Sync + 'static {
    fn emit(&self, event: GatewayDiagnostic);
}
pub struct NoopDiagnosticSink;
impl DiagnosticSink for NoopDiagnosticSink {
    fn emit(&self, _: GatewayDiagnostic) {}
}
