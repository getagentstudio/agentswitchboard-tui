//! Approvals and questions for the screen (`R51`, `M16`): one port, `SessionApprovalSource`,
//! with Central's Person-Link behind it in remote mode and a seeded stand-in in fixture mode.
//! Every answer goes to Central as the signed-in person, never over the link to the daemon.

pub use agentstudio_gateway_core::approvals::{approval_wire_mapping, session_approval_source};
pub mod central_approval_source;
pub mod fixture_approval_source;
