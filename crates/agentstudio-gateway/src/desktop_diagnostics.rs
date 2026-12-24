use agentstudio_gateway_core::ports::diagnostic_sink::GatewayDiagnostic as Event;
pub use agentstudio_gateway_core::ports::diagnostic_sink::{DiagnosticSink, GatewayDiagnostic};
/// Names each event on stderr.
pub struct StderrDiagnosticSink;
impl DiagnosticSink for StderrDiagnosticSink {
    fn emit(&self, event: Event) {
        eprintln!("{}", marker(event))
    }
}
fn marker(event: Event) -> String {
    match event {
        Event::Dispatch {
            tool,
            request,
            detail,
        } => format!("gateway-dispatch tool={tool} request={request:?}{detail}"),
        Event::ApprovalDecided { request, outcome } => {
            format!("gateway-approval-decided request={request:?} outcome={outcome}")
        }
        Event::ObservationOpen(id) => format!("gateway-observation-open request={id:?}"),
        Event::ObservationClose(id) => format!("gateway-observation-close request={id:?}"),
        Event::ObservationRefused { request, reason } => {
            format!("gateway-observation-refused request={request:?} reason={reason}")
        }
        Event::NoPeer => "gateway-link-refused stage=peer-directory reason=no-peer".into(),
        Event::Reconnected(n) => format!("gateway-link reconnected connection={n}"),
        Event::DialRefused(reason) => {
            format!("gateway-link reconnect-dial-refused reason={reason}")
        }
        Event::TicketRefused(reason) => {
            format!("gateway-link reconnect-ticket-refused reason={reason}")
        }
        Event::RefreshSent => "gateway-ticket-refresh-sent".into(),
        Event::RefreshRefused(reason) => format!("gateway-ticket-refresh-refused reason={reason}"),
        Event::ReloadRefused(reason) => format!("gateway-reload-refused reason={reason}"),
    }
}
#[cfg(test)]
#[path = "desktop_diagnostics_test.rs"]
mod tests;
