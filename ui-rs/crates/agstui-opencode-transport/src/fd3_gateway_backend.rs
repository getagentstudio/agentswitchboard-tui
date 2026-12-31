use agentstudio_gateway_contract::local_approval_wire::{
    ApprovalDecideArguments, ApprovalDecideReply, SessionApprovalsArguments, SessionApprovalsReply,
};
use agentstudio_gateway_contract::session_command_wire::{
    SessionBodyRangeArguments, SessionCommandArguments, SessionCommandResult,
    SessionCommandStatusArguments,
};
use agentstudio_gateway_contract::session_commands_ext_wire::{
    ClientTool, SessionCapabilitiesArguments, SessionCreateArguments, SessionCreateReply,
};
use agentstudio_gateway_contract::session_contract::SessionRef;
use agentstudio_gateway_contract::session_focus_wire::{SessionFocusArguments, SessionFocusResult};
use agentstudio_gateway_contract::session_list_wire::{SessionListArguments, SessionListReply};
use agentstudio_gateway_contract::session_read_wire::{
    ReadPageArguments, ReadPageReply, SearchArguments, SearchReply,
};
use futures_util::future::BoxFuture;

use crate::gateway_envelope::{decode_page, decode_result, transport};
use crate::{Fd3HttpClient, HttpResponse, Method, gateway_events::observations};
use agentstudio_gateway_contract::{
    local_gateway_wire::{
        COMMAND_REQUEST_BYTES, COMMAND_RESPONSE_BYTES, REQUEST_BYTES, RESPONSE_BYTES,
        VERSION_HEADER, WIRE_VERSION,
    },
    session_contract::ObserveArguments,
};
use agstui_driving_core::{BackendError, GatewayBackendPort, ObservationStream};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json, value::RawValue};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

pub struct Fd3GatewayBackend {
    http: Arc<Fd3HttpClient>,
    serial: AtomicU64,
}

impl Fd3GatewayBackend {
    pub fn new(http: Arc<Fd3HttpClient>) -> Self {
        Self {
            http,
            serial: AtomicU64::new(1),
        }
    }
    async fn send(
        &self,
        name: &str,
        args: impl Serialize,
        accept: &str,
    ) -> Result<(String, HttpResponse), BackendError> {
        let id = self.serial.fetch_add(1, Ordering::Relaxed).to_string();
        let request = json!({
            "jsonrpc":"2.0", "id":id, "method":"tools/call",
            "params":{"name":name,"arguments":args}
        });
        let wire = serde_json::to_vec(&request).map_err(transport)?;
        if wire.len()
            > if name == "session_command_submit" {
                COMMAND_REQUEST_BYTES
            } else if name
                == agentstudio_gateway_contract::session_commands_ext_wire::ATTACHMENT_APPEND
            {
                REQUEST_BYTES + 4096
            } else {
                REQUEST_BYTES
            }
        {
            return Err(transport("gateway request too large"));
        }
        let mut headers = vec![
            (VERSION_HEADER, WIRE_VERSION),
            ("content-type", "application/json"),
            ("accept", accept),
        ];
        if name == "events_observe" {
            headers.push((
                agentstudio_gateway_contract::observation_records::TURN_EVENTS_HEADER,
                "1",
            ));
            headers.push((
                agentstudio_gateway_contract::observation_records::WAITING_HEADER,
                "1",
            ));
        }
        if name == "session_list" {
            headers.push((
                agentstudio_gateway_contract::session_list_wire::DIRECTORY_HEADER,
                "1",
            ));
        }
        let response = self
            .http
            .send(Method::Post, &headers, &wire)
            .await
            .map_err(transport)?;
        if name == "events_observe"
            && response.status == 200
            && response.content_type == "application/json"
        {
            decode_result::<serde_json::Value>(
                &response.bytes(RESPONSE_BYTES).await.map_err(transport)?,
                &id,
            )?;
            return Err(transport("missing observation stream"));
        }
        if response.status != 200 || response.content_type != accept {
            return Err(transport(format!(
                "gateway HTTP {} ({})",
                response.status, response.content_type
            )));
        }
        Ok((id, response))
    }
    async fn call<R: DeserializeOwned>(
        &self,
        name: &str,
        args: impl Serialize,
    ) -> Result<R, BackendError> {
        let (id, response) = self.send(name, args, "application/json").await?;
        let limit = if name.starts_with("session_command_") {
            COMMAND_RESPONSE_BYTES
        } else {
            RESPONSE_BYTES
        };
        decode_result(&response.bytes(limit).await.map_err(transport)?, &id)
    }
    async fn command(
        &self,
        name: &str,
        args: impl Serialize,
        id: &str,
    ) -> Result<SessionCommandResult, BackendError> {
        if !agentstudio_link_core::request_ids::valid_command_id(id) {
            return Err(transport("invalid command id"));
        }
        let result: SessionCommandResult = self.call(name, args).await?;
        if result.command_id != id {
            return Err(transport("command id mismatch"));
        }
        Ok(result)
    }
}

impl GatewayBackendPort for Fd3GatewayBackend {
    fn list_sessions(
        &self,
        args: SessionListArguments,
    ) -> BoxFuture<'_, Result<SessionListReply, BackendError>> {
        Box::pin(async move { self.call("session_list", args).await })
    }
    fn read_page(
        &self,
        args: ReadPageArguments,
    ) -> BoxFuture<'_, Result<ReadPageReply, BackendError>> {
        Box::pin(async move {
            let raw: Box<RawValue> = self.call("session_read_page", &args).await?;
            let reply = decode_page(&raw)?;
            let (ReadPageReply::Ok { target, .. }
            | ReadPageReply::HitTooDeep { target, .. }
            | ReadPageReply::HitExpired { target }
            | ReadPageReply::StartAgain { target, .. }
            | ReadPageReply::MessageTooLarge { target, .. }) = &reply;
            if target != &args.target {
                return Err(transport("page target mismatch"));
            }
            Ok(reply)
        })
    }
    fn search(&self, args: SearchArguments) -> BoxFuture<'_, Result<SearchReply, BackendError>> {
        Box::pin(async move { self.call("session_search", args).await })
    }
    fn focus_session(
        &self,
        args: SessionFocusArguments,
    ) -> BoxFuture<'_, Result<SessionFocusResult, BackendError>> {
        Box::pin(async move { self.call("session_focus", args).await })
    }
    fn submit_command(
        &self,
        args: SessionCommandArguments,
    ) -> BoxFuture<'_, Result<SessionCommandResult, BackendError>> {
        Box::pin(async move {
            if args.request.contains_key("address") || args.request.contains_key("readVersion") {
                return Err(transport("daemon-owned command field"));
            }
            self.command(
                "session_command_submit",
                &args,
                args.request
                    .get("requestId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| transport("missing command id"))?,
            )
            .await
        })
    }
    fn interrupt_command(
        &self,
        args: SessionCommandArguments,
    ) -> BoxFuture<'_, Result<SessionCommandResult, BackendError>> {
        Box::pin(async move {
            if args.request.contains_key("address") || args.request.contains_key("readVersion") {
                return Err(transport("daemon-owned command field"));
            }
            self.command(
                "session_command_interrupt",
                &args,
                args.request
                    .get("requestId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| transport("missing command id"))?,
            )
            .await
        })
    }
    fn command_status(
        &self,
        args: SessionCommandStatusArguments,
    ) -> BoxFuture<'_, Result<SessionCommandResult, BackendError>> {
        Box::pin(async move {
            self.command("session_command_status", &args, &args.command_id)
                .await
        })
    }
    fn read_body_range(
        &self,
        args: SessionBodyRangeArguments,
    ) -> BoxFuture<'_, Result<SessionCommandResult, BackendError>> {
        Box::pin(async move {
            if args.request.contains_key("address") || args.request.contains_key("readVersion") {
                return Err(transport("daemon-owned command field"));
            }
            self.command("session_command_body_range", &args, &args.command_id)
                .await
        })
    }
    fn session_activity(
        &self,
        query: agentstudio_gateway_contract::session_activity::ActivityQuery,
    ) -> BoxFuture<
        '_,
        Result<Option<agentstudio_gateway_contract::session_activity::ActivityReply>, BackendError>,
    > {
        Box::pin(async move {
            match self.call("session_activity", query).await {
                // The old dispatcher refuses an unknown tool before reading its arguments.
                Err(BackendError::Transport { message })
                    if message.starts_with("gateway HTTP 403 ")
                        || message.starts_with("gateway HTTP 400 ") =>
                {
                    Ok(None)
                }
                other => other.map(Some),
            }
        })
    }
    fn list_approvals(
        &self,
        args: SessionApprovalsArguments,
    ) -> BoxFuture<'_, Result<SessionApprovalsReply, BackendError>> {
        Box::pin(async move { self.call("session_approvals_list", args).await })
    }
    fn decide_approval(
        &self,
        args: ApprovalDecideArguments,
    ) -> BoxFuture<'_, Result<ApprovalDecideReply, BackendError>> {
        Box::pin(async move { self.call("approval_decide", args).await })
    }
    fn create_session(
        &self,
        args: SessionCreateArguments,
    ) -> BoxFuture<'_, Result<SessionCreateReply, BackendError>> {
        Box::pin(async move { self.call("session_create", args).await })
    }
    fn client_tool(&self, tool: ClientTool) -> BoxFuture<'_, Result<Value, BackendError>> {
        Box::pin(async move {
            let omit_effort =
                matches!(tool, ClientTool::SessionSettingsChange { effort: None, .. });
            let mut call = serde_json::to_value(tool).map_err(transport)?;
            if omit_effort
                && let Some(arguments) = call.get_mut("arguments").and_then(Value::as_object_mut)
            {
                arguments.remove("effort");
            }
            let name = call
                .get("tool")
                .and_then(Value::as_str)
                .ok_or_else(|| transport("missing tool"))?;
            let arguments = call
                .get("arguments")
                .ok_or_else(|| transport("missing arguments"))?;
            self.call(name, arguments).await
        })
    }
    fn session_capabilities(
        &self,
        args: SessionCapabilitiesArguments,
    ) -> BoxFuture<'_, Result<agstui_driving_core::CapabilitiesResult, BackendError>> {
        Box::pin(async move {
            use agentstudio_gateway_contract::session_commands_ext_wire::{Routed, client};
            let (id, response) = self
                .send("session_capabilities", args, "application/json")
                .await?;
            let wire = response.bytes(RESPONSE_BYTES).await.map_err(transport)?;
            let value = match crate::gateway_envelope::capability_reply(&wire, &id)? {
                Ok(value) => value,
                Err(ending) => return Ok(Err(ending)),
            };
            // The prior gateway wraps capabilities in a status envelope.
            // A 403 by itself cannot distinguish age from a scope refusal.
            if value.get("status").and_then(Value::as_str) == Some("ready")
                && value
                    .pointer("/capabilities/supportsStructuredStaging")
                    .is_some_and(Value::is_boolean)
                && value
                    .pointer("/capabilities/remoteWorkingDirectory")
                    .is_some_and(Value::is_string)
            {
                return Ok(Err("olderGateway".into()));
            }
            let reply: Routed<client::CapabilitiesResponse> =
                serde_json::from_value(value).map_err(transport)?;
            Ok(match reply {
                Routed::Reply(client::ClientReply::Answer(caps)) => Ok(Box::new(caps)),
                Routed::Reply(client::ClientReply::End(client::ClientEnding::Refused)) => {
                    Err("refused".into())
                }
                Routed::Reply(client::ClientReply::End(_)) => Err("offline".into()),
                Routed::Older(_) => Err("olderRouter".into()),
            })
        })
    }
    fn observe_return(
        &self,
        page: ReadPageArguments,
    ) -> BoxFuture<'_, Result<(ObservationStream, Option<ReadPageReply>), BackendError>> {
        Box::pin(async move {
            use agentstudio_gateway_contract::session_read_wire::RecoveryObservation;
            let target = page.target.clone();
            if !target.is_valid() {
                return Err(transport("invalid observation target"));
            }
            let observe = ObserveArguments {
                target: target.clone(),
                timeout_seconds: 86400,
                max_events: 4096,
                max_bytes: 1_048_576,
                after_sequence: None,
                epoch: None,
            };
            let (id, mut response) = self
                .send(
                    "events_observe",
                    RecoveryObservation { observe, page },
                    "text/event-stream",
                )
                .await?;
            let mut data = String::new();
            loop {
                let (name, part) = response
                    .next_event()
                    .await
                    .map_err(transport)?
                    .ok_or_else(|| transport("missing recovery page"))?;
                let chunk: String = serde_json::from_str(&part).map_err(transport)?;
                if chunk.is_empty() || data.len() + chunk.len() > RESPONSE_BYTES {
                    return Err(transport("invalid recovery page size"));
                }
                data.push_str(&chunk);
                match name.as_str() {
                    "recoveryPart" => {}
                    "recoveryEnd" => break,
                    _ => return Err(transport("invalid recovery page frame")),
                }
            }
            let reply = decode_page(&RawValue::from_string(data).map_err(transport)?)?;
            if !matches!(&reply,ReadPageReply::Ok{target:session,..}|ReadPageReply::MessageTooLarge{target:session,..} if *session==target)
            {
                return Err(transport("invalid recovery page"));
            }
            Ok((observations(response, id, target), Some(reply)))
        })
    }

    fn observe(
        &self,
        target: SessionRef,
    ) -> BoxFuture<'_, Result<ObservationStream, BackendError>> {
        Box::pin(async move {
            if !target.is_valid() {
                return Err(transport("invalid observation target"));
            }
            let args = ObserveArguments {
                target: target.clone(),
                timeout_seconds: 86400,
                max_events: 4096,
                max_bytes: 1_048_576,
                after_sequence: None,
                epoch: None,
            };
            let (id, response) = self
                .send("events_observe", args, "text/event-stream")
                .await?;
            Ok(observations(response, id, target))
        })
    }
}
