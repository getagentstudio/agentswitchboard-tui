//! Session discovery, inspection and focus on the gateway.
use super::{
    GatewayCallOutcome,
    tool_json_encoding::{encode_source_error, encode_tool_response, refusal},
};
use crate::remote::central_session_list::{CentralListError, CentralSessionListSource};
use crate::session::{
    gateway_scope::GatewayScope,
    page_service::PageService,
    session_source::{SessionSource, SessionSourceError, SourceReadError},
};
use agentstudio_gateway_contract::{
    local_gateway_wire::EnvelopeCode,
    session_contract::InspectArguments,
    session_focus_wire::SessionFocusArguments,
    session_list_wire::SessionListArguments,
    session_read_wire::{
        ORDINARY_PAGE_MESSAGE_LIMIT, PageSelector, ReadPageArguments, SEARCH_HIT_LIMIT,
        SEARCH_OPEN_MESSAGE_LIMIT, SearchArguments, SearchScope,
    },
};
use tokio_util::sync::CancellationToken;

pub(super) async fn answer_session_control<Source: SessionSource + 'static>(
    tool: &str,
    arguments: &str,
    scope: &GatewayScope,
    source: &Source,
    session_list: Option<&dyn CentralSessionListSource>,
    context: super::DispatchContext<'_>,
    cancellation: CancellationToken,
) -> GatewayCallOutcome {
    let id = context.id.clone();
    match tool {
        "provider_session_inspect" => {
            let Ok(arguments) = serde_json::from_str::<InspectArguments>(arguments) else {
                return refusal(EnvelopeCode::InvalidFrame);
            };
            if !arguments.target.is_valid() || !scope.allows(&arguments.target) {
                return refusal(EnvelopeCode::ScopeDenied);
            }
            context.record("provider_session_inspect", String::new());
            match source.inspect(arguments).await {
                Ok(result) => encode_tool_response(id, result, false),
                Err(error) => encode_source_error(id, error),
            }
        }
        "session_focus" => {
            let Ok(arguments) = serde_json::from_str::<SessionFocusArguments>(arguments) else {
                return refusal(EnvelopeCode::InvalidFrame);
            };
            if !arguments.target.is_valid() || !scope.allows(&arguments.target) {
                return refusal(EnvelopeCode::ScopeDenied);
            }
            // Switch numbers count from 1: a 0 is no switch the screen made.
            if arguments.switch_number == 0 {
                return refusal(EnvelopeCode::InvalidFrame);
            }
            context.record(
                "session_focus",
                format!(" switch={}", arguments.switch_number),
            );
            match source
                .switch_focus(arguments.target, arguments.switch_number)
                .await
            {
                Ok(result) => encode_tool_response(id, result, false),
                Err(error) => encode_source_error(id, error),
            }
        }
        "session_list" => {
            context.record("session_list", String::new());
            let Ok(arguments) = serde_json::from_str::<SessionListArguments>(arguments) else {
                return refusal(EnvelopeCode::InvalidFrame);
            };
            if let Some(id) = &arguments.workspace_id
                && !uuid::Uuid::try_parse(id).is_ok_and(|value| {
                    value.get_version_num() == 7
                        && value.get_variant() == uuid::Variant::RFC4122
                        && value.to_string() == *id
                })
            {
                return refusal(EnvelopeCode::InvalidFrame);
            }
            let Some(session_list) = session_list else {
                return refusal(EnvelopeCode::ScopeDenied);
            };
            let read = match (arguments.directory_read, arguments.title_filter.as_ref()) {
                (Some(_), Some(_)) => return refusal(EnvelopeCode::InvalidFrame),
                (Some(mode), None) => session_list.directory(mode, cancellation),
                (None, filter) => session_list.list(filter, cancellation),
            };
            match read.await {
                Ok(reply) => {
                    let mut list = scope.filter_list(reply, arguments.workspace_id.as_deref());
                    if !context.directory {
                        list.machines = None;
                        list.workspaces = None;
                    } else if source.client_tools_available()
                        && let Some(machines) = &mut list.machines
                    {
                        for machine in machines {
                            machine.reachable = machine
                                .endpoints
                                .iter()
                                .any(|endpoint| source.reachable(endpoint));
                        }
                    }
                    encode_tool_response(id, list, false)
                }
                Err(CentralListError::Refused("login-required")) => encode_tool_response(
                    id,
                    serde_json::json!({"mcpResult":"error","kind":"unavailable","message":"login-required"}),
                    true,
                ),
                Err(CentralListError::Cancelled) => {
                    encode_source_error(id, SourceReadError::Cancelled)
                }
                Err(_) => encode_source_error(id, SessionSourceError::Unavailable),
            }
        }

        _ => refusal(EnvelopeCode::ScopeDenied),
    }
}

pub(super) async fn answer_search<Source: SessionSource + 'static>(
    arguments: &str,
    scope: &GatewayScope,
    pages: &PageService<Source>,
    context: super::DispatchContext<'_>,
    cancellation: CancellationToken,
) -> GatewayCallOutcome {
    let id = context.id.clone();
    let Ok(arguments) = serde_json::from_str::<SearchArguments>(arguments) else {
        return refusal(EnvelopeCode::InvalidFrame);
    };
    let SearchScope::Workspace { endpoint } = &arguments.scope;
    if !scope.allows_endpoint(endpoint) {
        return refusal(EnvelopeCode::ScopeDenied);
    }
    if !(1..=SEARCH_HIT_LIMIT).contains(&arguments.limit) {
        return refusal(EnvelopeCode::InvalidFrame);
    }
    context.record(
        "session_search",
        format!(" word_bytes={}", arguments.words.as_str().len()),
    );
    match pages.search(arguments, scope, cancellation).await {
        Ok(reply) => encode_tool_response(id, reply, false),
        Err(error) => encode_source_error(id, error),
    }
}

pub(super) async fn answer_page<Source: SessionSource + 'static>(
    arguments: &str,
    scope: &GatewayScope,
    pages: &PageService<Source>,
    context: super::DispatchContext<'_>,
    cancellation: CancellationToken,
) -> GatewayCallOutcome {
    let id = context.id.clone();
    let Ok(arguments) = serde_json::from_str::<ReadPageArguments>(arguments) else {
        return refusal(EnvelopeCode::InvalidFrame);
    };
    if !arguments.target.is_valid() || !scope.allows(&arguments.target) {
        return refusal(EnvelopeCode::ScopeDenied);
    }
    let message_ceiling = match arguments.selector {
        PageSelector::NewestThroughHit { .. } => SEARCH_OPEN_MESSAGE_LIMIT,
        _ => ORDINARY_PAGE_MESSAGE_LIMIT,
    };
    if !(1..=message_ceiling).contains(&arguments.message_limit) || arguments.max_bytes == 0 {
        return refusal(EnvelopeCode::InvalidFrame);
    }
    context.record(
        "session_read_page",
        format!(
            " selector={:?} messages={}",
            arguments.selector, arguments.message_limit
        ),
    );
    match pages.read_page(arguments, cancellation).await {
        Ok(reply) => encode_tool_response(id, reply, false),
        Err(error) => encode_source_error(id, error),
    }
}
