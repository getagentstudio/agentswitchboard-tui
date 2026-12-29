mod activity_dispatch;
mod approval_dispatch;
mod client_dispatch;
mod driving_dispatch;
pub mod gateway_service;
mod gateway_service_typed;
mod observation_order;
pub mod observation_stream;
mod observation_tap;
mod session_control_dispatch;
mod start_catalog;
mod tool_json_encoding;
mod workspace_dispatch;
use crate::ports::diagnostic_sink::{DiagnosticSink, GatewayDiagnostic};
use agentstudio_gateway_contract::local_gateway_wire::{EnvelopeCode, RequestId};
pub use driving_dispatch::SUBMIT_TOOL;
pub use gateway_service::{GatewayService, GatewayToolCall, MAX_CONCURRENT_OBSERVATIONS};
pub use observation_stream::{ObservationFrame, ObservationFrameStream};
pub enum GatewayCallOutcome {
    UnaryJson { body: Vec<u8> },
    Refusal(EnvelopeCode),
    Observation(ObservationFrameStream),
}
struct DispatchContext<'a> {
    pub id: RequestId,
    pub directory: bool,
    pub diagnostics: &'a dyn DiagnosticSink,
}
impl DispatchContext<'_> {
    fn record(&self, tool: &str, detail: String) {
        self.diagnostics.emit(GatewayDiagnostic::Dispatch {
            tool: tool.to_owned(),
            request: self.id.clone(),
            detail,
        })
    }
}
/// Checks the first source frame before admitting an SSE-backed observation.
pub fn accepts_initial_observation(
    frame: &agentstudio_gateway_contract::observation_records::SessionObservation,
) -> bool {
    observation_order::check_initial(frame)
}
