//! The driving tools on the Unix gateway (M4, gw/DEL-05): each tool's arguments read as the
//! contract's closed shape and checked against the gateway's scope before the source is asked,
//! as the read tools are. A frame that is not the tool's shape is invalid; a session outside
//! the scope is denied.

use agentstudio_gateway_contract::{
    local_gateway_wire::EnvelopeCode,
    session_command_wire::{
        SessionBodyRangeArguments, SessionCommandArguments, SessionCommandStatusArguments,
    },
    session_contract::SessionRef,
};
use serde_json::value::RawValue;

use crate::session::{gateway_scope::GatewayScope, session_source::DrivingCall};

/// The one tool whose request may pass `REQUEST_BYTES`: a prompt of up to 4 MiB.
pub(super) const SUBMIT_TOOL: &str = "session_command_submit";

/// The driving call `name` names, read from `arguments`; `None` when `name` is no driving tool.
pub(super) fn driving_call(
    name: &str,
    arguments: &RawValue,
    scope: &GatewayScope,
) -> Option<Result<DrivingCall, EnvelopeCode>> {
    let call = match name {
        SUBMIT_TOOL => {
            read::<SessionCommandArguments>(arguments).map(|arguments| DrivingCall::Submit {
                target: arguments.target,
                request: arguments.request,
            })
        }
        "session_command_interrupt" => {
            read::<SessionCommandArguments>(arguments).map(|arguments| DrivingCall::Interrupt {
                target: arguments.target,
                request: arguments.request,
            })
        }
        "session_command_status" => {
            read::<SessionCommandStatusArguments>(arguments).map(|arguments| DrivingCall::Status {
                target: arguments.target,
                command_id: arguments.command_id,
            })
        }
        "session_command_body_range" => {
            read::<SessionBodyRangeArguments>(arguments).map(|arguments| DrivingCall::BodyRange {
                target: arguments.target,
                command_id: arguments.command_id,
                request: arguments.request,
            })
        }
        _ => return None,
    };
    Some(call.and_then(|call| in_scope(call.target(), scope).map(|()| call)))
}

fn read<Arguments: serde::de::DeserializeOwned>(
    arguments: &RawValue,
) -> Result<Arguments, EnvelopeCode> {
    serde_json::from_str(arguments.get()).map_err(|_| EnvelopeCode::InvalidFrame)
}

fn in_scope(target: &SessionRef, scope: &GatewayScope) -> Result<(), EnvelopeCode> {
    if target.is_valid() && scope.allows(target) {
        Ok(())
    } else {
        Err(EnvelopeCode::ScopeDenied)
    }
}
