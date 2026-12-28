//! A side question starts in the confirmed child through the ordinary chat routes.
use crate::SwitchboardTransport;
use agstui_projection::router_reason_words::{REQUEST_FAILED, request_reason};
use futures_util::StreamExt;
use serde_json::json;

pub(crate) async fn reason(mut error: adapter_api::transport::Response) -> String {
    let Some(Ok(body)) = error.body.next().await else {
        return REQUEST_FAILED.into();
    };
    request_reason(&String::from_utf8_lossy(&body))
}

use agentstudio_gateway_contract::{
    session_command_wire::{SessionCommandOutcome as Outcome, SessionCommandResult},
    session_contract::SessionRef,
};
use agstui_driving_core::{DriveEvent, ValidatedCommandRequest};
use agstui_projection::router_reason_words as words;
use serde_json::Value;

fn rejection(result: &SessionCommandResult) -> Option<String> {
    match result.outcome {
        Outcome::Refused { reason } => Some(words::command_refused(reason).into()),
        Outcome::NotTaken { reason } => Some(words::not_taken(reason, "this Mac")),
        Outcome::UnknownCommand | Outcome::NotAdmitted | Outcome::Cancelled => {
            Some("The question didn't arrive.".into())
        }
        _ => result
            .router_reply
            .as_ref()?
            .pointer("/ending/reason")?
            .as_str()
            .map(words::refusal),
    }
}

impl SwitchboardTransport {
    async fn child_command(
        &self,
        target: &SessionRef,
        action: Value,
        prompt: Option<&str>,
    ) -> Result<SessionCommandResult, String> {
        let id = self.fresh_id().map_err(|_| REQUEST_FAILED)?;
        let mut wire = json!({"requestId":id,"expiresAtMs":self.clock.now_unix_ms().saturating_add(60000),"action":action});
        if prompt.is_some()
            && let Some(fields) = wire.as_object_mut()
        {
            fields.insert("displayAlias".into(), format!("msg_{id}").into());
        }
        let request = ValidatedCommandRequest::parse(
            serde_json::from_value(wire).map_err(|_| REQUEST_FAILED)?,
        )
        .map_err(|_| "The question couldn't be prepared.")?;
        let effect = {
            let mut state = self.lock();
            if state.archived.contains(target)
                || state.relay_lost.is_some()
                || state
                    .attachment
                    .as_ref()
                    .is_some_and(|a| a.target == *target && a.projection.revoked())
            {
                return Err("Chat unavailable.".into());
            }
            let event = match prompt {
                Some(text) => DriveEvent::SubmitPrompt {
                    target: target.clone(),
                    request,
                    fallback_composer_text: Some(text.into()),
                },
                None => DriveEvent::SubmitSessionAction {
                    target: target.clone(),
                    request,
                },
            };
            state.core.apply(event).pop()
        };
        let reply = self.submit_effect(target.clone(), id.clone(), effect).await;
        if prompt.is_some() {
            self.schedule_status(target.clone(), id.clone());
        }
        match reply {
            Ok(result) => Ok(result),
            Err(_)
                if self
                    .lock()
                    .core
                    .commands()
                    .get(&id)
                    .is_some_and(crate::prompt_recovery::uncertain) =>
            {
                Err(words::UNKNOWN_OUTCOME.into())
            }
            Err(error) => Err(reason(error).await),
        }
    }

    pub async fn send_fork_question(
        &self,
        parent: &SessionRef,
        child: &str,
        question: &str,
    ) -> Result<Option<String>, String> {
        let target = SessionRef {
            endpoint: parent.endpoint.clone(),
            session_id: child.into(),
        };
        if parent == &target
            || !target.is_valid()
            || self
                .lock()
                .forks
                .get(&target)
                .is_none_or(|origin| &origin.parent != parent)
        {
            self.keep_question(
                parent.clone(),
                question.into(),
                "The fork couldn't be confirmed.".into(),
            );
            return Err("The fork couldn't be confirmed.".into());
        }
        let rename = self
            .child_command(
                &target,
                json!({"kind":"renameSession","title":format!("btw: {question}")}),
                None,
            )
            .await;
        let warning = match rename {
            Ok(reply)
                if matches!(reply.outcome, Outcome::OnRecord { .. })
                    && reply
                        .router_reply
                        .as_ref()
                        .and_then(|r| r.pointer("/ending/kind"))
                        .and_then(Value::as_str)
                        == Some("renamed") =>
            {
                let name = format!("btw: {question}");
                self.update_screen(|state| {
                    self.learn_name(
                        state,
                        &target,
                        crate::session_names::NameSource::Manual(&name),
                    )
                });
                None
            }
            Ok(reply) => Some(rejection(&reply).unwrap_or_else(|| words::UNKNOWN_OUTCOME.into())),
            Err(reason) => Some(reason),
        };
        let result=self.child_command(&target,json!({"kind":"autoPrompt","parts":[{"kind":"text","text":question}],"settings":{}}),Some(question)).await;
        let reason = match result {
            Ok(reply) if crate::command_routes::recorded(&reply) => return Ok(warning),
            Ok(reply) => rejection(&reply).unwrap_or_else(|| words::UNKNOWN_OUTCOME.into()),
            Err(reason) => reason,
        };
        if reason != words::UNKNOWN_OUTCOME {
            self.keep_question(target, question.into(), reason.clone());
        }
        Err(reason)
    }
}
