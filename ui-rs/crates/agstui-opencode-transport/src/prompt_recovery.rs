//! A status read may return a draft. It may never submit one.
use crate::{
    SwitchboardTransport,
    opencode_transport::{ReturnedPrompt, Screen},
};
use agentstudio_gateway_contract::{
    session_command_wire::{
        SessionCommandOutcome as Outcome, SessionCommandStatusArguments as Status,
    },
    session_contract::SessionRef,
};
use agstui_driving_core::{CommandKind, CommandLifecycle as Life, TrackedCommand};
use agstui_projection::router_reason_words as words;
use std::time::Duration;

pub(crate) fn uncertain(cmd: &TrackedCommand) -> bool {
    matches!(
        cmd.lifecycle,
        Life::UncertainTransport { .. }
            | Life::Wire(
                Outcome::Unknown { .. }
                    | Outcome::UnknownCommand
                    | Outcome::CannotTellYet
                    | Outcome::Unreachable
                    | Outcome::Waiting
                    | Outcome::InFlight
                    | Outcome::Staging
            )
    )
}
fn rejection(cmd: &TrackedCommand) -> Option<String> {
    let Life::Wire(outcome) = &cmd.lifecycle else {
        return None;
    };
    Some(match outcome {
        Outcome::NotAdmitted => "The prompt wasn't admitted.".into(),
        Outcome::Cancelled => "The prompt was cancelled.".into(),
        Outcome::Refused { reason } => words::command_refused(*reason).into(),
        Outcome::OnRecord { .. } => {
            let reply = cmd.router_reply.as_ref()?;
            if reply
                .pointer("/outcome/standing")
                .is_some_and(|v| v == "refused")
            {
                return Some(
                    reply
                        .pointer("/outcome/refusal")
                        .and_then(serde_json::Value::as_str)
                        .map(words::refusal)
                        .unwrap_or_else(|| "The Router refused this prompt.".into()),
                );
            }
            let ending = reply.get("ending")?;
            if ending.get("kind")?.as_str()? != "refused" {
                return None;
            }
            ending
                .get("reason")
                .and_then(serde_json::Value::as_str)
                .map(words::refusal)
                .unwrap_or_else(|| "The Router refused this prompt.".into())
        }
        _ => return None,
    })
}

fn can_poll(screen: &Screen, args: &Status) -> bool {
    let reopening = screen.reopen_requests.get(&args.target) == Some(&args.command_id);
    screen.relay_lost.is_none()
        && !screen.archived.contains(&args.target)
        && !screen.attachment.as_ref().is_some_and(|a| {
            a.target == args.target
                && (a.projection.revoked() || (!reopening && a.lost_at_ms.is_some()))
        })
        && screen
            .core
            .commands()
            .get(&args.command_id)
            .is_some_and(|c| {
                c.target == args.target
                    && (reopening || c.kind == CommandKind::Prompt)
                    && uncertain(c)
            })
}

impl SwitchboardTransport {
    pub(crate) fn after_status(&self, args: Status) {
        let mut screen = self.lock();
        if let Some(cmd) = screen.core.commands().get(&args.command_id)
            && cmd.kind == CommandKind::Prompt
            && cmd.target == args.target
            && let Some(reason) = rejection(cmd)
            && let Some(text) = cmd.returned_text.clone()
            && screen.recovery.returned.insert(args.command_id.clone())
        {
            screen.recovery.drafts.push_back(ReturnedPrompt {
                target: args.target,
                text,
                reason,
            });
            return;
        }
        drop(screen);
        self.schedule_status(args.target, args.command_id);
    }
    pub(crate) fn schedule_status(&self, target: SessionRef, command_id: String) {
        let args = Status { target, command_id };
        let mut screen = self.lock();
        if !can_poll(&screen, &args) || !screen.recovery.polling.insert(args.command_id.clone()) {
            return;
        }
        drop(screen);
        let owner = self.clone();
        tokio::spawn(async move {
            for seconds in [1, 2, 4, 8, 16, 30] {
                let deadline = owner.clock.now().after(Duration::from_secs(seconds));
                owner.clock.sleep_until(deadline).await;
                if !can_poll(&owner.lock(), &args) {
                    break;
                }
                owner.check_status(args.clone()).await;
                if !can_poll(&owner.lock(), &args) {
                    break;
                }
            }
            owner.lock().recovery.polling.remove(&args.command_id);
            owner.notify_change();
        });
    }
    pub fn keep_question(&self, target: SessionRef, text: String, reason: String) {
        self.update_screen(|screen| {
            screen.recovery.drafts.push_back(ReturnedPrompt {
                target,
                text,
                reason,
            })
        });
    }
    pub fn take_undelivered(&self, id: &str) -> Option<(String, String)> {
        let mut state = self.lock();
        let target = state
            .focused
            .as_ref()
            .filter(|t| t.session_id == id && !state.archived.contains(*t))?;
        if state
            .attachment
            .as_ref()
            .is_none_or(|a| a.projection.revoked() || a.target != *target)
        {
            return None;
        }
        let position = state
            .recovery
            .drafts
            .iter()
            .position(|item| &item.target == target)?;
        state
            .recovery
            .drafts
            .remove(position)
            .map(|item| (item.text, item.reason))
    }
}
