use crate::{
    SwitchboardTransport,
    opencode_route_table::{ActionRoute, json_response, refusal},
    opencode_transport::Reply,
};
use adapter_api::transport::Response;
use agentstudio_gateway_contract::{
    observation_records::QueuePauseReason, session_command_wire::SessionCommandOutcome,
    session_contract::SessionRef,
};
use agstui_driving_core::{DriveEvent, ValidatedCommandRequest};
use agstui_projection::{ProjectedItem, SanitizedText, SessionProjection};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rename {
    title: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fork {
    before: Option<String>,
    #[serde(alias = "cutItemId")]
    cut_item_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueueUpdate {
    #[serde(alias = "delivery")]
    action: Option<QueueAction>,
    #[serde(alias = "expectedVersion")]
    expected_version: Option<u32>,
}
#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum QueueAction {
    #[serde(alias = "steer")]
    SendNow,
    Delete,
    PullBack,
    Resume,
}

enum Expected {
    Renamed,
    Forked,
    RewindRefusal,
    Queue(QueueAction),
}

fn invalid() -> Response {
    refusal(400, "invalid session action")
}
fn unconfirmed() -> Response {
    refusal(409, "command not confirmed")
}
fn conflict(reason: &str) -> Response {
    let safe = SanitizedText::sanitize(reason);
    json_response(
        409,
        json!({"_tag":"SessionCommandRefused","error":safe.as_str(),"message":safe.as_str()}),
    )
}

fn queue_request(
    route: ActionRoute<'_>,
    key: &str,
    body: &[u8],
    projection: &SessionProjection,
) -> Result<(Value, Expected), Response> {
    let update: QueueUpdate = serde_json::from_slice(body).map_err(|_| invalid())?;
    let action = match (route, update.action) {
        (ActionRoute::Delete(_), None | Some(QueueAction::Delete)) => QueueAction::Delete,
        (
            ActionRoute::Update(_),
            Some(action @ (QueueAction::PullBack | QueueAction::SendNow | QueueAction::Resume)),
        ) => action,
        _ => return Err(invalid()),
    };
    // OpenCode's DELETE has no body. Its inbox ID carries the displayed version.
    let (id, version) = match key.split_once(':') {
        Some((id, suffix)) => {
            let version = suffix.parse::<u32>().map_err(|_| invalid())?;
            if update.expected_version.is_some_and(|v| v != version) {
                return Err(invalid());
            }
            (id, version)
        }
        None => (key, update.expected_version.ok_or_else(invalid)?),
    };
    let entry = projection
        .waiting_prompts()
        .iter()
        .find(|e| e.entry_id == id)
        .ok_or_else(|| conflict("UnknownEntry"))?;
    if entry.version.get() != version {
        return Err(conflict("VersionMismatch"));
    }
    let kind = match action {
        QueueAction::Delete => "deleteQueued",
        QueueAction::PullBack => "pullBackQueued",
        QueueAction::SendNow => "sendQueuedNow",
        QueueAction::Resume => {
            if !matches!(
                projection.queue_paused(),
                Some(
                    QueuePauseReason::Restart
                        | QueuePauseReason::UserInterrupt
                        | QueuePauseReason::Unspecified
                )
            ) {
                return Err(conflict("Queue resume unavailable"));
            }
            // The Router resumes the entire queue. It accepts no entry fields.
            return Ok((json!({"kind":"resumeQueue"}), Expected::Queue(action)));
        }
    };
    Ok((
        json!({"kind":kind,"targetRequestId":id,"expectedVersion":version}),
        Expected::Queue(action),
    ))
}

fn parse_action(
    route: ActionRoute<'_>,
    body: &[u8],
    projection: &SessionProjection,
) -> Result<(Value, Expected), Response> {
    let body = if body.is_empty() {
        b"{}".as_slice()
    } else {
        body
    };
    match route {
        ActionRoute::Delete(key) | ActionRoute::Update(key) => {
            queue_request(route, key, body, projection)
        }
        ActionRoute::Rewind => Ok((json!({"kind":"rewindSession"}), Expected::RewindRefusal)),
        ActionRoute::Rename => {
            let Rename { title } = serde_json::from_slice(body).map_err(|_| invalid())?;
            if SanitizedText::sanitize(&title).as_str().trim().is_empty() {
                return Err(refusal(400, "title required"));
            }
            Ok((
                json!({"kind":"renameSession","title":title}),
                Expected::Renamed,
            ))
        }
        ActionRoute::Fork => {
            let input: Fork = serde_json::from_slice(body).map_err(|_| invalid())?;
            let action = match (input.before, input.cut_item_id) {
                (Some(stable), None) => {
                    let Some(ProjectedItem::UserMessage { item_id, .. }) = projection
                        .messages()
                        .iter()
                        .find(|m| m.stable_id == stable)
                        .and_then(|m| m.items.first())
                    else {
                        return Err(conflict("Unknown fork point"));
                    };
                    json!({"kind":"forkSession","cutItemId":item_id})
                }
                (None, Some(id)) if !id.trim().is_empty() => {
                    json!({"kind":"forkSession","cutItemId":id})
                }
                (None, None) => json!({"kind":"forkSession"}),
                _ => return Err(invalid()),
            };
            Ok((action, Expected::Forked))
        }
    }
}

impl SwitchboardTransport {
    pub(crate) fn inbox(&self, id: &str) -> Reply {
        let state = self.lock();
        let Some(a) = state
            .attachment
            .as_ref()
            .filter(|a| a.target.session_id == id)
        else {
            return Ok(json_response(200, json!({"data":[]})));
        };
        if a.projection.revoked() {
            return Err(refusal(403, "attachment revoked"));
        }
        // The Router reports no time for a waiting prompt. Show it as of this attachment.
        let created = a.opened_at_ms;
        let rows:Vec<_>=a.projection.waiting_prompts().iter().map(|entry|{
            let text=SanitizedText::sanitize(&entry.preview);
            json!({"id":format!("{}:{}",entry.entry_id,entry.version),"sessionID":id,"type":"user",
                "time":{"created":created},"payload":{"text":text.as_str()},"delivery":"queue",
                "entry_id":entry.entry_id,"version":entry.version,"state":entry.state,"order":entry.order,"preview":text.as_str()})
        }).collect();
        Ok(json_response(
            200,
            json!({"data":rows,"paused":a.projection.queue_paused()}),
        ))
    }

    pub(crate) async fn session_action(
        &self,
        id: &str,
        route: ActionRoute<'_>,
        body: &[u8],
    ) -> Reply {
        let command_id = self.fresh_id()?;
        let (target, expected, effect, generation) = {
            let mut state = self.lock();
            let a = state
                .attachment
                .as_ref()
                .filter(|a| {
                    a.target.session_id == id
                        && Some(&a.target) == state.focused.as_ref()
                        && state.core.active_focus() == Some(&a.target)
                })
                .ok_or_else(|| refusal(409, "session is not focused"))?;
            if a.projection.revoked() {
                return Err(refusal(403, "attachment revoked"));
            }
            if a.projection.needs_fresh_cut() {
                return Err(conflict("Refresh session first"));
            }
            let target = a.target.clone();
            let (action, expected) = parse_action(route, body, &a.projection)?;
            let wire = json!({"requestId":command_id,"expiresAtMs":self.clock.now_unix_ms().saturating_add(60_000),"action":action});
            let request = ValidatedCommandRequest::parse(
                serde_json::from_value(wire).map_err(|_| invalid())?,
            )
            .map_err(|_| invalid())?;
            let effect = state
                .core
                .apply(DriveEvent::SubmitSessionAction {
                    target: target.clone(),
                    request,
                })
                .pop();
            (target, expected, effect, state.generation)
        };
        let result = self
            .submit_effect(target.clone(), command_id.clone(), effect)
            .await?;
        if !matches!(result.outcome, SessionCommandOutcome::OnRecord { .. }) {
            return Err(unconfirmed());
        }
        let ending = result
            .router_reply
            .as_ref()
            .and_then(|r| r.get("ending"))
            .ok_or_else(unconfirmed)?;
        {
            let state = self.lock();
            if state.generation != generation
                || state.focused.as_ref() != Some(&target)
                || state
                    .attachment
                    .as_ref()
                    .is_none_or(|a| a.projection.revoked())
            {
                return Err(conflict("Session changed"));
            }
        }
        match ending.get("kind").and_then(Value::as_str) {
            Some("refused") => Err(conflict(
                match ending.get("reason").and_then(Value::as_str) {
                    Some("forkUnsupported") => "ForkUnsupported",
                    Some("rewindUnsupported") => "RewindUnsupported",
                    Some(other) => other,
                    None => "Refused",
                },
            )),
            Some("beingDelivered") => Err(conflict("BeingDelivered")),
            Some("alreadyPlaced") => Err(conflict("AlreadyPlaced")),
            Some("renamed") if matches!(expected, Expected::Renamed) => {
                let title = ending
                    .get("title")
                    .and_then(Value::as_str)
                    .ok_or_else(unconfirmed)?;
                let safe = SanitizedText::sanitize(title);
                self.update_screen(|state| {
                    // A later provider title replay must not undo what the user chose here.
                    state
                        .manual_titles
                        .insert(target.clone(), safe.as_str().to_owned());
                    state.core.apply_confirmed_title(&target, safe.as_str())
                });
                self.emit(
                    "session.renamed",
                    json!({"sessionID":id,"title":safe.as_str()}),
                );
                Ok(json_response(204, Value::Null))
            }
            Some("forked") if matches!(expected, Expected::Forked) => {
                self.fork_reply(&target, ending).await
            }
            Some("queueChanged") => queue_reply(expected, &command_id, ending),
            _ => Err(unconfirmed()),
        }
    }

    async fn fork_reply(&self, parent: &SessionRef, ending: &Value) -> Reply {
        let id = ending
            .pointer("/child/sessionId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty() && *id != parent.session_id)
            .ok_or_else(unconfirmed)?;
        if self.refresh_sessions().await
            && let Ok((target, session)) = self.listed(id)
            && target.endpoint == parent.endpoint
        {
            return Ok(json_response(
                200,
                json!({"data":self.listed_info(&session)}),
            ));
        }
        Err(conflict("Fork created, refresh sessions to open it"))
    }
}

fn queue_reply(expected: Expected, command_id: &str, ending: &Value) -> Reply {
    let change = ending.pointer("/change/kind").and_then(Value::as_str);
    match (expected, change) {
        (Expected::Queue(QueueAction::SendNow), Some("released"))
        | (Expected::Queue(QueueAction::Delete), Some("deleted"))
        | (Expected::Queue(QueueAction::Resume), Some("resumed")) => {
            Ok(json_response(204, Value::Null))
        }
        (Expected::Queue(QueueAction::PullBack), Some("pulledBack")) => {
            let parts = ending
                .pointer("/change/parts")
                .and_then(Value::as_array)
                .filter(|p| !p.is_empty())
                .ok_or_else(unconfirmed)?;
            let mut text = String::new();
            for part in parts {
                if part.get("kind").and_then(Value::as_str) != Some("text") {
                    return Err(conflict("Full prompt body required"));
                }
                text.push_str(
                    part.get("text")
                        .and_then(Value::as_str)
                        .ok_or_else(unconfirmed)?,
                );
            }
            Ok(json_response(
                200,
                json!({"data":{"command_id":command_id, "text":SanitizedText::sanitize(&text).as_str()}}),
            ))
        }
        _ => Err(unconfirmed()),
    }
}
