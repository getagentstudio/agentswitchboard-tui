use bytes::Bytes;
use http_body_util::combinators::UnsyncBoxBody;
use hyper::Response;
use std::convert::Infallible;
mod http_response_encoding;
mod socket_parent_path;
pub(crate) use socket_parent_path::create_private_directories;
pub mod unix_gateway_server;
type GatewayBody = UnsyncBoxBody<Bytes, Infallible>;
type GatewayResponse = Response<GatewayBody>;
pub use agentstudio_gateway_core::service::accepts_initial_observation;
#[cfg(test)]
#[path = "approval_routes_test.rs"]
mod approval_routes_test;
#[cfg(test)]
#[path = "workspace_ext_routes_test.rs"]
mod workspace_ext_routes_test;
