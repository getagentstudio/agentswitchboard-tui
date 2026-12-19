use std::convert::Infallible;

use bytes::Bytes;
use http_body_util::combinators::UnsyncBoxBody;
use hyper::Response;

mod approval_routes;
mod driving_routes;
mod observation_order;
mod observation_response;
mod observation_tap;
mod session_control_routes;
mod socket_parent_path;
mod tool_response_encoding;
pub mod unix_gateway_server;
mod workspace_ext_routes;

type GatewayBody = UnsyncBoxBody<Bytes, Infallible>;
type GatewayResponse = Response<GatewayBody>;

/// Checks the first source frame before admitting an SSE-backed observation.
pub fn accepts_initial_observation(
    frame: &agentstudio_gateway_contract::observation_records::SessionObservation,
) -> bool {
    observation_order::check_initial(frame)
}
