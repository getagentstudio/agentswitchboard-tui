//! A side question starts in the confirmed child through the ordinary chat routes.
use crate::SwitchboardTransport;
use agstui_projection::router_reason_words::{REQUEST_FAILED, request_reason};
use futures_util::StreamExt;
use serde_json::{Value, json};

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

fn rejection(result: &SessionCommandResult) -> Option<String> {
    match result.outcome {
        Outcome::Refused { reason } => Some(words::command_refused(reason).into()),
        Outcome::NotTaken { reason } => Some(words::not_taken(reason, "this Mac")),
        Outcome::NotAdmitted | Outcome::Cancelled => Some("The question didn't arrive.".into()),
        Outcome::OnRecord { .. } => {
            let ending = result.router_reply.as_ref()?.get("ending")?;
            (ending.get("kind")? == "refused").then(|| {
                ending
                    .get("reason")
                    .and_then(Value::as_str)
                    .map_or_else(|| REQUEST_FAILED.to_owned(), words::refusal)
            })
        }
        _ => None,
    }
}

impl SwitchboardTransport {
    async fn child_command(
        &self,
        target: &SessionRef,
        action: Value,
        prompt: Option<&str>,
    ) -> Result<Option<SessionCommandResult>, String> {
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
        let effect = effect.ok_or(REQUEST_FAILED)?;
        let reply = self
            .submit_effect(target.clone(), id.clone(), Some(effect))
            .await;
        if prompt.is_some() {
            self.schedule_status(target.clone(), id);
        }
        // After dispatch, a missing or mismatched reply proves nothing about delivery.
        match reply {
            Ok(reply) => match rejection(&reply) {
                Some(reason) => Err(reason),
                None if matches!(reply.outcome, Outcome::OnRecord { .. }) => Ok(Some(reply)),
                None => Ok(None),
            },
            Err(_) => Ok(None),
        }
    }

    pub async fn ask_side_question(&self, parent: &SessionRef, question: &str) -> SideQuestion {
        let refuse = |reason: String| {
            self.keep_question(parent.clone(), format!("/btw {question}"), reason.clone());
            SideQuestion::Refused(reason)
        };
        if let Some(block) = self.send_block(&parent.session_id) {
            return refuse(block.into());
        }
        let reply = match self
            .child_command(parent, json!({"kind":"forkSession"}), None)
            .await
        {
            Ok(None) => return SideQuestion::Unknown,
            Err(reason) => return refuse(reason),
            Ok(Some(answer)) => answer,
        };
        let Some(id) = reply
            .router_reply
            .as_ref()
            .and_then(|v| v.get("ending"))
            .filter(|e| e.get("kind").is_some_and(|kind| kind == "forked"))
            .and_then(|e| e.pointer("/child/sessionId"))
            .and_then(Value::as_str)
        else {
            return SideQuestion::Unknown;
        };
        let child = SessionRef {
            endpoint: parent.endpoint.clone(),
            session_id: id.into(),
        };
        if child == *parent || !child.is_valid() {
            return SideQuestion::Unknown;
        }
        self.remember_fork(parent, child.clone());
        let title = format!("btw: {question}");
        let unsent = || {
            let message = format!(
                "The side chat for “{question}” was made but your question wasn't sent. It is in its composer."
            );
            self.keep_question(child.clone(), question.into(), message.clone());
            SideQuestion::Made {
                child: child.clone(),
                notice: Some(message),
            }
        };
        if !self.refresh_sessions().await || !self.can_open_fork(&child) {
            return unsent();
        }
        let rename = self
            .child_command(&child, json!({"kind":"renameSession","title":title}), None)
            .await;
        let renamed = rename
            .ok()
            .flatten()
            .and_then(|result| result.router_reply)
            .is_some_and(|reply| {
                reply
                    .pointer("/ending/kind")
                    .is_some_and(|kind| kind == "renamed")
            });
        if renamed {
            self.update_screen(|s| {
                self.learn_name(s, &child, crate::session_names::NameSource::Manual(&title))
            });
        }
        let warning = (!renamed).then(|| "The side chat couldn't be named.".to_owned());
        let prompt =
            json!({"kind":"autoPrompt","parts":[{"kind":"text","text":question}],"settings":{}});
        let notice = match self.child_command(&child, prompt, Some(question)).await {
            Ok(Some(result)) if crate::command_routes::recorded(&result) => warning,
            Err(_) => return unsent(),
            _ => Some(words::UNKNOWN_OUTCOME.into()),
        };
        SideQuestion::Made { child, notice }
    }
}

pub enum SideQuestion {
    Refused(String),
    Unknown,
    Made {
        child: SessionRef,
        notice: Option<String>,
    },
}
