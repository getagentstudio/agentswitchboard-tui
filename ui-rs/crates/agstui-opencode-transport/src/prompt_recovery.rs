//! A status read may return a draft. It may never submit one.
use crate::{SwitchboardTransport, opencode_transport::Screen};
use agentstudio_gateway_contract::{
    session_command_wire::{
        SessionCommandOutcome as Outcome, SessionCommandStatusArguments as Status,
    },
    session_contract::SessionRef,
};
use agstui_driving_core::writing_book::{Delivery, Destination, EditorDraft, Writing};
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
                    | Outcome::CheckingStatus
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
    let reopening = screen.reopen_request(&args.target) == Some(args.command_id.as_str());
    !screen.connection.relay_closed()
        && !screen.is_archived(&args.target)
        && !screen.attachment.as_ref().is_some_and(|a| {
            a.target == args.target
                && (a.projection.revoked() || (!reopening && !screen.connection.live()))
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

use agentstudio_link_core::LinkInstant;
const RETRY_SECONDS: [u64; 6] = [1, 2, 4, 8, 16, 30];
use crate::opencode_transport::StatusCheck;
impl StatusCheck {
    fn recent(&self, now: LinkInstant) -> bool {
        now.as_millis().saturating_sub(self.created.as_millis()) < 600_000
    }
    fn schedule(&mut self, now: LinkInstant) {
        self.next = RETRY_SECONDS
            .get(self.attempt)
            .map(|delay| now.after(Duration::from_secs(*delay)));
        self.attempt += 1;
    }
}
impl SwitchboardTransport {
    pub(crate) fn after_status(&self, args: Status) {
        self.reconcile_writing(&args.target, &args.command_id, true);
    }

    pub(crate) fn reconcile_writing(&self, target: &SessionRef, id: &str, status: bool) {
        let mut state = self.lock();
        let Some(cmd) = state
            .core
            .commands()
            .get(id)
            .filter(|c| &c.target == target && c.kind == CommandKind::Prompt)
        else {
            return;
        };
        let refused = rejection(cmd);
        let result = if uncertain(cmd) || matches!(cmd.lifecycle, Life::Submitting) {
            Delivery::Uncertain
        } else if refused.is_some() || matches!(cmd.lifecycle, Life::Wire(Outcome::NotTaken { .. }))
        {
            Delivery::Refused
        } else {
            Delivery::Accepted
        };
        let text = cmd.returned_text.clone();
        let book = state.core.writing_mut();
        book.settle(target, id, result);
        if status && let (Some(reason), Some(text)) = (refused, text) {
            book.offer(
                Destination::Chat(target.clone()),
                id.to_owned(),
                text,
                Some(reason),
            );
        }
    }

    pub(crate) fn schedule_status(&self, target: SessionRef, command_id: String) {
        let args = Status { target, command_id };
        let mut screen = self.lock();
        if !screen
            .core
            .commands()
            .get(&args.command_id)
            .is_some_and(uncertain)
        {
            return;
        }
        let now = self.clock.now();
        let mut check = StatusCheck {
            args,
            created: now,
            next: None,
            attempt: 0,
        };
        check.schedule(now);
        let recovery = &mut screen.recovery;
        recovery.recent.push_front(check);
        recovery.recent.truncate(8);
        drop(screen);
        self.start_status_worker(false);
    }
    pub(crate) fn start_status_worker(&self, reconnect: bool) {
        let mut screen = self.lock();
        let recovery = &mut screen.recovery;
        if recovery.recent.is_empty() {
            return;
        }
        if reconnect {
            let now = self.clock.now();
            for check in &mut recovery.recent {
                check.next = Some(now);
                check.attempt = 0;
            }
        }
        if recovery.worker {
            recovery.changed.notify_one();
            return;
        }
        recovery.worker = true;
        let owner = self.clone();
        tokio::spawn(async move {
            owner.poll_status().await;
        });
    }
    async fn poll_status(&self) {
        let wake = self.lock().recovery.changed.clone();
        loop {
            let now = self.clock.now();
            let (deadline, args, attempt) = {
                let mut screen = self.lock();
                let next = screen
                    .recovery
                    .recent
                    .iter()
                    .filter(|check| check.recent(now) && can_poll(&screen, &check.args))
                    .filter_map(|check| Some((check.next?, check.args.clone(), check.attempt)))
                    .min_by_key(|(at, _, _)| at.as_millis());
                let Some(next) = next else {
                    screen.recovery.worker = false;
                    return;
                };
                next
            };
            if deadline.as_millis() > now.as_millis() {
                tokio::select! {()=wake.notified()=>continue,()=self.clock.sleep_until(deadline)=>continue}
            }
            let read = self.check_status(args.clone());
            tokio::pin!(read);
            loop {
                tokio::select! {
                    biased;
                    ()=wake.notified()=>{
                        let state=self.lock();
                        if !state.recovery.recent.iter().any(|check|check.args.command_id==args.command_id){break;}
                    }
                    ()=&mut read=>{
                        if let Some(check)=self.lock().recovery.recent.iter_mut().find(|check|check.args.command_id==args.command_id&&check.attempt==attempt){
                            check.schedule(self.clock.now());
                        }
                        break;
                    }
                }
            }
        }
    }
    pub(crate) fn keep_question(&self, target: SessionRef, text: String) {
        self.update_screen(|screen| {
            screen
                .core
                .writing_mut()
                .queue_text(Destination::Chat(target), text)
        });
    }

    pub fn editor_destination(&self, id: &str) -> Option<Destination> {
        let screen = self.lock();
        if let Some((_, target)) = screen
            .selection
            .alias
            .as_ref()
            .filter(|(alias, _)| alias == id)
        {
            return Some(Destination::Chat(target.clone()));
        }
        if let Some(target) = screen
            .focused
            .as_ref()
            .filter(|target| target.session_id == id)
        {
            return Some(Destination::Chat(target.clone()));
        }
        self.listed_on(&screen, id)
            .ok()
            .map(|(target, _)| Destination::Chat(target))
    }

    pub fn defer_chat_typing(&self, id: &str, first: String, text: String) {
        let mut state = self.lock();
        let destination = state
            .selection
            .alias
            .iter()
            .chain(&state.selection.admission_alias)
            .find(|(alias, _)| alias == id)
            .map(|(_, target)| target.clone())
            .or_else(|| state.focused.clone().filter(|t| t.session_id == id))
            .or_else(|| self.listed_on(&state, id).ok().map(|(t, _)| t))
            .map_or_else(|| Destination::Provisional(id.into()), Destination::Chat);
        let starting = state.selection.pending_start() == Some(id);
        let failed = matches!(&state.selection.provisional,Some(crate::client_selection::ProvisionalTab::Failed(alias)) if alias==id);
        let destination = if starting || failed {
            Destination::Provisional(id.into())
        } else {
            destination
        };
        let book = state.core.writing_mut();
        book.queue_continuation(destination, first, text);
        if failed {
            book.resolve_provisional(id, None);
        }
        drop(state);
        self.notify_change();
    }
    pub fn defer_home_text(&self, text: String) {
        self.lock()
            .core
            .writing_mut()
            .queue_text(Destination::Home, text);
    }
    pub fn park_editor(&self, destination: Destination, editor: EditorDraft) {
        self.lock().core.writing_mut().park(destination, editor);
    }

    pub fn offer_return(&self, target: &SessionRef, operation: &str, text: String) {
        let mut screen = self.lock();
        let book = screen.core.writing_mut();
        let dest = Destination::Chat(target.clone());
        if book.offer(dest, operation.into(), text, None).is_some() {
            drop(screen);
            self.notify_change();
        }
    }

    pub fn waiting_writing(&self, id: Option<&str>) -> Option<Writing> {
        let state = self.lock();
        let dest = match id {
            Some(id) => {
                let target = state
                    .focused
                    .as_ref()
                    .filter(|t| t.session_id == id && !state.is_archived(t))?;
                if state
                    .attachment
                    .as_ref()
                    .is_none_or(|a| a.projection.revoked() || a.target != *target)
                {
                    return None;
                }
                Destination::Chat(target.clone())
            }
            None if state.focused.is_none() => Destination::Home,
            None => return None,
        };
        state.core.writing().waiting(&dest).cloned()
    }

    pub fn confirm_writing(&self, item: &Writing, observed: &str) -> bool {
        let mut state = self.lock();
        let current = match &item.destination {
            Destination::Home => state.focused.is_none(),
            Destination::Chat(target) => {
                state.focused.as_ref() == Some(target)
                    && !state.is_archived(target)
                    && state
                        .attachment
                        .as_ref()
                        .is_some_and(|a| a.target == *target && !a.projection.revoked())
            }
            Destination::Provisional(_) => false,
        };
        if !current
            || !state
                .core
                .writing_mut()
                .confirm(&item.destination, item.revision, observed)
        {
            return false;
        }
        drop(state);
        self.notify_change();
        true
    }

    #[cfg(test)]
    pub(crate) fn take_undelivered(&self, id: &str) -> Option<(String, Option<String>)> {
        let item = self.waiting_writing(Some(id))?;
        self.confirm_writing(&item, &item.text)
            .then_some((item.text, item.reason))
    }
}
