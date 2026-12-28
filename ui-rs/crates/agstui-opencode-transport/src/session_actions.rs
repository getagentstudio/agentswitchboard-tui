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
    Compacted(Option<String>),
    Closed,
    Archived,
    Answered(Option<String>),
    ChatClosed,
    Renamed,
    Forked,
    RewindRefusal,
    Queue(QueueAction),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompactInput {
    id: Option<String>,
    delivery: Option<adapter_api::generated::SessionInboxDelivery>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Question {
    question: String,
    #[serde(default, deserialize_with = "provided_thread")]
    side_chat_id: Option<String>,
}

fn provided_thread<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<String>, D::Error> {
    String::deserialize(input).map(Some)
}

fn request_error(route: ActionRoute<'_>, status: u16, reason: &str) -> Response {
    match route {
        ActionRoute::Fork => action_refusal(route, reason),
        _ => refusal(status, reason),
    }
}

fn action_refusal(route: ActionRoute<'_>, reason: &str) -> Response {
    // The generated fork client discards the body for 409. It declares 400.
    if matches!(route, ActionRoute::Fork) {
        let safe = SanitizedText::sanitize(reason);
        return json_response(400, json!({"error":safe.as_str(),"message":safe.as_str()}));
    }
    conflict(reason)
}

fn conflict(reason: &str) -> Response {
    let safe = SanitizedText::sanitize(reason);
    json_response(409, json!({"error":safe.as_str(),"message":safe.as_str()}))
}

fn queue_request(
    route: ActionRoute<'_>,
    key: &str,
    body: &[u8],
    projection: &SessionProjection,
) -> Result<(Value, Expected), Response> {
    let invalid = || refusal(400, "invalid session action");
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
        .ok_or_else(|| {
            conflict(&agstui_projection::router_reason_words::refusal(
                "unknownEntry",
            ))
        })?;
    if entry.version.get() != version {
        return Err(conflict(&agstui_projection::router_reason_words::refusal(
            "versionMismatch",
        )));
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
    let invalid = || request_error(route, 400, "invalid session action");
    let body = if body.is_empty() {
        b"{}".as_slice()
    } else {
        body
    };
    if !body
        .iter()
        .find(|b| !b.is_ascii_whitespace())
        .is_some_and(|b| *b == b'{')
    {
        return Err(invalid());
    }
    match route {
        ActionRoute::Compact => {
            let input: CompactInput = serde_json::from_slice(body).map_err(|_| invalid())?;
            if input
                .id
                .as_ref()
                .is_some_and(|id| id.trim().is_empty() || id.chars().any(char::is_control))
                || matches!(
                    input.delivery,
                    Some(adapter_api::generated::SessionInboxDelivery::Queue)
                )
            {
                return Err(invalid());
            }
            Ok((
                json!({"kind":"compactSession"}),
                Expected::Compacted(input.id),
            ))
        }
        ActionRoute::SideChat => {
            let input: Question = serde_json::from_slice(body).map_err(|_| invalid())?;
            let action = match &input.side_chat_id {
                Some(thread) => {
                    json!({"kind":"sideChat","question":input.question,"sideChatId":thread})
                }
                None => json!({"kind":"sideChat","question":input.question}),
            };
            Ok((action, Expected::Answered(input.side_chat_id)))
        }
        ActionRoute::Close | ActionRoute::Archive | ActionRoute::CloseSideChat(_) => {
            let fields: serde_json::Map<String, Value> =
                serde_json::from_slice(body).map_err(|_| invalid())?;
            if !fields.is_empty() {
                return Err(invalid());
            }
            match route {
                ActionRoute::Close => Ok((json!({"kind":"closeSession"}), Expected::Closed)),
                ActionRoute::Archive => Ok((json!({"kind":"archiveSession"}), Expected::Archived)),
                ActionRoute::CloseSideChat(thread) => {
                    let id =
                        crate::projection_pages::decode_path_segment(thread).ok_or_else(invalid)?;
                    Ok((
                        json!({"kind":"closeSideChat","sideChatId":id}),
                        Expected::ChatClosed,
                    ))
                }
                _ => Err(invalid()),
            }
        }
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
                        return Err(action_refusal(route, "Unknown fork point"));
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
                "entry_id":entry.entry_id,"version":entry.version,"state":entry.state,"order":entry.order,"preview":text.as_str(),"reason":entry.reason})
        }).collect();
        Ok(json_response(
            200,
            json!({"data":rows,"paused":a.projection.queue_paused(),"unreadableWaiting":a.projection.unreadable_waiting}),
        ))
    }

    pub(crate) async fn session_action(
        &self,
        id: &str,
        route: ActionRoute<'_>,
        body: &[u8],
    ) -> Reply {
        let unconfirmed = || {
            request_error(
                route,
                409,
                agstui_projection::router_reason_words::UNKNOWN_OUTCOME,
            )
        };
        let command_id = self.fresh_id().map_err(|error| match route {
            ActionRoute::Fork => action_refusal(route, "Could not create a fork request ID"),
            _ => error,
        })?;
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
                .ok_or_else(|| request_error(route, 409, "session is not focused"))?;
            if a.projection.revoked() {
                return Err(refusal(403, "attachment revoked"));
            }
            if matches!(route, ActionRoute::Compact | ActionRoute::Fork)
                && let Some(reason) = state.selection.send_block(&a.target)
            {
                return Err(action_refusal(route, reason));
            }
            if a.projection.needs_fresh_cut() {
                return Err(action_refusal(route, "Refresh session first"));
            }
            let target = a.target.clone();
            if state.archived.contains(&target) && !matches!(route, ActionRoute::CloseSideChat(_)) {
                return Err(action_refusal(
                    route,
                    agstui_projection::router_reason_words::ARCHIVED,
                ));
            }
            if matches!(route, ActionRoute::Compact)
                && let Some(crate::client_selection::CatalogNotice::OlderRouter(message)) =
                    &state.selection.catalog_notice
            {
                return Err(action_refusal(route, message));
            }
            let (action, expected) = parse_action(route, body, &a.projection)?;
            let wire = json!({"requestId":command_id,"expiresAtMs":self.clock.now_unix_ms().saturating_add(60_000),"action":action});
            let invalid = || request_error(route, 400, "invalid session action");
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
        let mac = self.session_mac(&target);
        let result = self
            .submit_effect(target.clone(), command_id.clone(), effect)
            .await
            .map_err(|error| match (route, error.status) {
                (ActionRoute::Fork, 403) => error,
                (ActionRoute::Fork, 409) => action_refusal(route, "command rejected"),
                (ActionRoute::Fork, _) => action_refusal(
                    route,
                    agstui_projection::router_reason_words::UNKNOWN_OUTCOME,
                ),
                _ => error,
            })?;
        if let SessionCommandOutcome::NotTaken { reason } = &result.outcome {
            let message = agstui_projection::router_reason_words::not_taken(*reason, &mac);
            return Err(action_refusal(route, &message));
        }
        if matches!(
            result.outcome,
            SessionCommandOutcome::Unknown { .. }
                | SessionCommandOutcome::CannotTellYet
                | SessionCommandOutcome::Unreachable
        ) {
            return Err(action_refusal(
                route,
                agstui_projection::router_reason_words::UNKNOWN_OUTCOME,
            ));
        }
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
            // Chat replies are delivered to the originating SessionRef in the plugin.
            // A different tab must never consume them, and revocation still wins.
            if state
                .attachment
                .as_ref()
                .is_some_and(|a| a.target == target && a.projection.revoked())
            {
                return Err(refusal(403, "attachment revoked"));
            }
            if !matches!(expected, Expected::Answered(_) | Expected::ChatClosed)
                && (state.generation != generation
                    || state.focused.as_ref() != Some(&target)
                    || state.attachment.is_none())
            {
                return Err(action_refusal(route, "Session changed"));
            }
        }
        match ending.get("kind").and_then(Value::as_str) {
            Some("mayHaveHappened") => Err(action_refusal(
                route,
                agstui_projection::router_reason_words::UNKNOWN_OUTCOME,
            )),
            Some("compactionStarted") if matches!(expected, Expected::Compacted(_)) => {
                let Expected::Compacted(proposed) = expected else {
                    return Err(unconfirmed());
                };
                let turn = ending
                    .get("turnId")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                    .ok_or_else(unconfirmed)?;
                let inbox = proposed.unwrap_or_else(|| format!("msg_{command_id}"));
                self.emit(
                    "session.inbox.delivered",
                    json!({"sessionID":id,"inboxID":inbox}),
                );
                Ok(json_response(
                    200,
                    json!({"data":{
                        "id":inbox,"sessionID":id,"time":{"created":self.clock.now_unix_ms()},
                        "type":"compaction","payload":{},"delivery":"steer","compacted":true,"turnId":turn
                    }}),
                ))
            }
            Some("closed") if matches!(expected, Expected::Closed) => {
                Ok(json_response(200, json!({"data":{"closed":true}})))
            }
            Some("archived") if matches!(expected, Expected::Archived) => {
                self.lock().archived.insert(target);
                Ok(json_response(200, json!({"data":{"archived":true}})))
            }
            Some("sideChatClosed") if matches!(expected, Expected::ChatClosed) => {
                Ok(json_response(200, json!({"data":{"closed":true}})))
            }
            Some("sideChatAnswered") => {
                let Expected::Answered(previous) = expected else {
                    return Err(unconfirmed());
                };
                let thread = ending
                    .get("sideChatId")
                    .and_then(Value::as_str)
                    .filter(|id| {
                        agentstudio_gateway_contract::session_command_wire::valid_side_chat_id(id)
                            && previous.as_deref().is_none_or(|old| old == *id)
                    })
                    .ok_or_else(unconfirmed)?;
                let answer = ending
                    .get("answerMarkdown")
                    .and_then(Value::as_str)
                    .filter(|text| text.len() <= 128 * 1024 && !text.trim().is_empty())
                    .ok_or_else(unconfirmed)?;
                Ok(json_response(
                    200,
                    json!({"data":{"sideChatId":thread,"answer":SanitizedText::sanitize(answer).as_str()}}),
                ))
            }
            Some("refused") => Err(action_refusal(
                route,
                &agstui_projection::router_reason_words::refusal(
                    ending
                        .get("reason")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                ),
            )),
            Some("beingDelivered") => Err(action_refusal(
                route,
                agstui_projection::router_reason_words::BEING_DELIVERED,
            )),
            Some("alreadyPlaced") => Err(action_refusal(
                route,
                agstui_projection::router_reason_words::ALREADY_PLACED,
            )),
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
            Some("queueChanged") if matches!(expected, Expected::Queue(_)) => {
                queue_reply(expected, &command_id, ending)
            }
            _ => Err(unconfirmed()),
        }
    }

    async fn fork_reply(&self, parent: &SessionRef, ending: &Value) -> Reply {
        let id = ending
            .pointer("/child/sessionId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty() && *id != parent.session_id)
            .ok_or_else(|| {
                action_refusal(
                    ActionRoute::Fork,
                    agstui_projection::router_reason_words::UNKNOWN_OUTCOME,
                )
            })?;
        if self.refresh_sessions().await
            && let Ok((target, session)) = self.listed(id)
            && target.endpoint == parent.endpoint
        {
            return Ok(json_response(
                200,
                json!({"data":self.listed_info(&session)}),
            ));
        }
        Err(action_refusal(
            ActionRoute::Fork,
            "Fork created, refresh sessions to open it",
        ))
    }
}

fn queue_reply(expected: Expected, command_id: &str, ending: &Value) -> Reply {
    let unconfirmed = || refusal(409, agstui_projection::router_reason_words::UNKNOWN_OUTCOME);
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
                if part.get("kind").and_then(Value::as_str) == Some("attachment")
                    && serde_json::from_value::<crate::prompt_files::ReturnedFile>(part.clone())
                        .is_ok()
                {
                    continue;
                }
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
