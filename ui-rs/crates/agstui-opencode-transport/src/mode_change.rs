//! A mode change owns the wait only while this session and this call are current.
use crate::{
    SwitchboardTransport,
    client_selection::{mode_id, needs_approval},
};
use agentstudio_gateway_contract::{
    session_commands_ext_wire::{ClientTool, client::SettingsChange},
    session_contract::SessionRef,
};
use state_machine_core::{
    EventTag, RefusalTag, StateMachine, StateMachineResult, StateTag, Transition, TransitionError,
};
use std::{sync::Arc, time::Duration};
use tokio::sync::oneshot;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Asked,
    Waiting,
    Taken,
    Refused,
    GivenUp,
}
impl StateTag for Phase {
    fn state_tag(&self) -> &'static str {
        match self {
            Self::Asked => "asked",
            Self::Waiting => "waiting",
            Self::Taken => "taken",
            Self::Refused => "refused",
            Self::GivenUp => "givenUp",
        }
    }
    fn is_terminal(&self) -> bool {
        matches!(self, Self::Taken | Self::Refused | Self::GivenUp)
    }
}
#[derive(Clone, Copy)]
enum Event {
    Slow,
    Applied,
    Rejected,
    Expired,
    Escape,
}
impl EventTag for Event {
    fn event_tag(&self) -> &'static str {
        match self {
            Self::Slow => "slow",
            Self::Applied => "applied",
            Self::Rejected => "rejected",
            Self::Expired => "expired",
            Self::Escape => "escape",
        }
    }
}
struct ModeChange;
enum Invalid {}
impl RefusalTag for Invalid {
    fn refusal_tag(&self) -> &'static str {
        match *self {}
    }
}
impl StateMachine for ModeChange {
    type State = Phase;
    type Event = Event;
    type Error = Invalid;
    type Effect = ();
    fn transition(state: &Phase, event: Event) -> StateMachineResult<Self> {
        use Phase::{Asked, GivenUp, Refused, Taken, Waiting};
        let next = match (state, event) {
            (Asked, Event::Slow) => Waiting,
            (Asked | Waiting, Event::Applied) => Taken,
            (Asked | Waiting, Event::Rejected) => Refused,
            (Asked | Waiting, Event::Expired | Event::Escape) => GivenUp,
            _ => {
                return Err(TransitionError::NotAllowed {
                    state: state.state_tag(),
                    event: event.event_tag(),
                });
            }
        };
        Ok((next, vec![]))
    }
    fn transitions() -> &'static [Transition] {
        const fn edge(
            from: &'static str,
            event: &'static str,
            to: &'static str,
            terminal: bool,
        ) -> Transition {
            Transition {
                from,
                event,
                to,
                terminal,
            }
        }
        const EDGES: &[Transition] = &[
            edge("asked", "slow", "waiting", false),
            edge("asked", "applied", "taken", true),
            edge("waiting", "applied", "taken", true),
            edge("asked", "rejected", "refused", true),
            edge("waiting", "rejected", "refused", true),
            edge("asked", "expired", "givenUp", true),
            edge("waiting", "expired", "givenUp", true),
            edge("asked", "escape", "givenUp", true),
            edge("waiting", "escape", "givenUp", true),
        ];
        EDGES
    }
}

/// An early capabilities read cannot settle a write still running on the Router.
pub(crate) enum Confirmation {
    Sending,
    Unknown(&'static str),
    Unconfirmed {
        outstanding: usize,
        failure: Option<Arc<()>>,
        settled: tokio::sync::watch::Sender<()>,
    },
}
impl Confirmation {
    pub(crate) fn readable(&self) -> bool {
        matches!(self, Self::Unconfirmed { outstanding: 0, .. })
    }
    pub(crate) fn blocks(&self) -> bool {
        !matches!(self, Self::Unknown(_))
    }
    pub(crate) fn failed_mode_read(
        &mut self,
        transport: &SwitchboardTransport,
        target: &SessionRef,
    ) {
        let Confirmation::Unconfirmed {
            outstanding: 0,
            failure,
            ..
        } = self
        else {
            return;
        };
        if failure.is_some() {
            return;
        }
        let token = Arc::new(());
        *failure = Some(token.clone());
        let owner = transport.clone();
        let target = target.clone();
        let deadline = owner.clock.now().after(Duration::from_secs(60));
        tokio::spawn(async move {
            owner.clock.sleep_until(deadline).await;
            let mut state = owner.lock();
            if let Some(entry) = state.selection.confirmations.get_mut(&target)
                && matches!(entry,Confirmation::Unconfirmed{outstanding:0,failure:Some(current),..} if Arc::ptr_eq(current,&token))
            {
                *entry = Confirmation::Unknown(
                    "Couldn't read the mode. Press Enter to send, or choose a mode.",
                );
                drop(state);
                owner.notify_change();
            }
        });
    }

    fn unconfirmed(&mut self) {
        if matches!(self, Self::Sending) {
            *self = Self::Unconfirmed {
                outstanding: 1,
                failure: None,
                settled: tokio::sync::watch::channel(()).0,
            };
        }
    }
}
pub(crate) struct PendingChange {
    target: SessionRef,
    phase: Phase,
    escape: Option<oneshot::Sender<()>>,
    ticket: Arc<()>,
}
type ModeReply = futures_util::future::BoxFuture<'static, Result<SettingsChange, String>>;
struct Wait<'a> {
    write: Option<(SessionRef, ModeReply)>,
    owner: &'a SwitchboardTransport,
    ticket: Arc<()>,
}
impl Wait<'_> {
    fn advance(&self, event: Event) -> Result<Phase, String> {
        let mut screen = self.owner.lock();
        let current = screen.focused.clone();
        let change = screen
            .selection
            .change
            .as_mut()
            .filter(|change| {
                Arc::ptr_eq(&change.ticket, &self.ticket)
                    && Some(&change.target) == current.as_ref()
            })
            .ok_or("The chat changed. Try again.")?;
        let (next, _) =
            ModeChange::transition(&change.phase, event).map_err(|_| "The change is over.")?;
        change.phase = next;
        drop(screen);
        self.owner.notify_change();
        Ok(next)
    }
}
impl Drop for Wait<'_> {
    fn drop(&mut self) {
        if let Some((target, response)) = self.write.take() {
            self.owner.observe_change(target, async move {
                let _ = response.await;
            });
        }
        let removed = self
            .owner
            .lock()
            .selection
            .change
            .take_if(|c| Arc::ptr_eq(&c.ticket, &self.ticket));
        if removed.is_some() {
            self.owner.notify_change();
        }
    }
}

impl SwitchboardTransport {
    pub fn mode_wait_line(&self) -> Option<&'static str> {
        let screen = self.lock();
        let target = screen.focused.as_ref()?;
        if let Some(Confirmation::Unknown(_)) = screen.selection.confirmations.get(target) {
            return Some("Mode not known");
        }
        let waiting = screen
            .selection
            .change
            .as_ref()
            .is_some_and(|c| c.target == *target && c.phase == Phase::Waiting);
        if matches!(
            screen.selection.confirmations.get(target),
            Some(Confirmation::Unconfirmed { .. })
        ) {
            return Some(if waiting {
                "Mode not confirmed · Esc to stop waiting"
            } else {
                "Mode not confirmed"
            });
        }
        waiting.then_some("Waiting for the mode change · Esc to stop waiting")
    }
    pub fn stop_mode_wait(&self, id: &str) -> bool {
        let mut screen = self.lock();
        let current = screen.focused.clone();
        screen
            .selection
            .change
            .as_mut()
            .filter(|c| {
                Some(&c.target) == current.as_ref()
                    && c.target.session_id == id
                    && !c.phase.is_terminal()
            })
            .and_then(|c| c.escape.take())
            .is_some_and(|send| send.send(()).is_ok())
    }
    pub fn take_selection_refusal(&self, id: &str) -> bool {
        let mut screen = self.lock();
        let target = screen.focused.clone();
        screen
            .selection
            .restore_selection
            .take_if(|t| target.as_ref() == Some(t) && t.session_id == id)
            .is_some()
    }
    pub fn mode_requires_approval(&self, label: &str) -> bool {
        let screen = self.lock();
        let selection = &screen.selection;
        if let Some((_, caps)) = selection
            .current
            .as_ref()
            .filter(|(target, _)| Some(target) == screen.focused.as_ref())
        {
            return mode_id(
                label,
                caps.agent_program,
                &caps.modes,
                caps.current.mode.as_deref(),
            )
            .is_some_and(|mode| needs_approval(caps.agent_program, mode));
        }
        selection
            .home
            .as_ref()
            .and_then(|cache| cache.result.get())
            .and_then(|r| r.as_ref().ok())
            .is_some_and(|options| {
                options.agents.iter().any(|agent| {
                    mode_id(label, agent.agent_program, &agent.modes, None)
                        .is_some_and(|id| needs_approval(agent.agent_program, id))
                })
            })
    }

    pub fn mode_unconfirmed(&self, id: &str) -> bool {
        let state = self.lock();
        state.focused.as_ref().is_some_and(|target| {
            target.session_id == id
                && matches!(
                    state.selection.confirmations.get(target),
                    Some(Confirmation::Unconfirmed { .. })
                )
        })
    }

    /// Compare with the label captured synchronously by the submit command.
    /// The read may finish before OpenCode polls its asynchronous model commit.
    pub async fn confirm_prompt_mode(&self, id: &str, shown: &str) -> Result<(), String> {
        self.await_confirmation(id).await?;
        let state = self.lock();
        let (target, caps) = state
            .selection
            .current
            .as_ref()
            .filter(|(target, _)| target.session_id == id && state.focused.as_ref() == Some(target))
            .ok_or("The chat changed. Try again.")?;
        if let Some(Confirmation::Unknown(reason)) = state.selection.confirmations.get(target) {
            return Err((*reason).into());
        }
        let mode = caps.current.mode.as_deref().ok_or("Mode not confirmed")?;
        if mode_id(shown, caps.agent_program, &caps.modes, Some(mode)) != Some(mode) {
            let name = caps
                .modes
                .iter()
                .find(|m| m.id == mode)
                .map_or("Auto", |m| m.name.as_str());
            return Err(format!("The mode is now {name}. Press Enter to send."));
        }
        Ok(())
    }

    pub(crate) async fn await_confirmation(&self, id: &str) -> Result<(), String> {
        let (target, previous, mut settled, mut escaped, wait, revision) = {
            let mut screen = self.lock();
            let Some(target) = screen
                .focused
                .clone()
                .filter(|t| t.session_id == screen.selection.resolve(id))
            else {
                return Ok(());
            };
            let Some(Confirmation::Unconfirmed { settled, .. }) =
                screen.selection.confirmations.get(&target)
            else {
                return Ok(());
            };
            let settled = settled.subscribe();
            let previous = screen
                .selection
                .current
                .as_ref()
                .filter(|(t, _)| t == &target)
                .and_then(|(_, caps)| caps.current.mode.clone());
            let (escape, escaped) = oneshot::channel();
            let ticket = Arc::new(());
            let wait = Wait {
                write: None,
                owner: self,
                ticket: ticket.clone(),
            };
            screen.selection.change = Some(PendingChange {
                target: target.clone(),
                phase: Phase::Waiting,
                escape: Some(escape),
                ticket,
            });
            (
                target,
                previous,
                settled,
                escaped,
                wait,
                screen.focus_revision.clone(),
            )
        };
        self.notify_change();
        tokio::select! {biased;
            _=&mut escaped=>return Err("Stopped waiting. Your prompt was not sent.".into()),
            _=settled.changed()=>{}
        }
        wait.advance(Event::Applied)?;
        let screen = self.lock();
        if let Some(Confirmation::Unknown(reason)) = screen.selection.confirmations.get(&target) {
            return Err((*reason).into());
        }
        let Some((_, caps)) = screen.selection.current.as_ref().filter(|(t, _)| {
            t == &target
                && Arc::ptr_eq(&revision, &screen.focus_revision)
                && !screen.selection.confirmations.contains_key(t)
        }) else {
            return Err("The chat changed. Try again.".into());
        };
        if caps.current.mode != previous {
            let name = caps
                .modes
                .iter()
                .find(|m| Some(&m.id) == caps.current.mode.as_ref())
                .map_or("Auto", |m| m.name.as_str());
            return Err(format!("The mode is now {name}. Press Enter to send."));
        }
        Ok(())
    }

    fn observe_change(
        &self,
        target: SessionRef,
        response: impl std::future::Future<Output = ()> + Send + 'static,
    ) {
        let mut screen = self.lock();
        let Some(entry) = screen.selection.confirmations.get_mut(&target) else {
            return;
        };
        entry.unconfirmed();
        screen.selection.choices_read = Default::default();
        drop(screen);
        self.notify_change();
        let owner = self.clone();
        tokio::spawn(async move {
            tokio::pin!(response);
            tokio::select! { biased;
                ()=&mut response=>{},
                ()=owner.poll_confirmation(&target)=>response.await,
            }
            {
                let mut screen = owner.lock();
                let Some(Confirmation::Unconfirmed { outstanding, .. }) =
                    screen.selection.confirmations.get_mut(&target)
                else {
                    return;
                };
                *outstanding -= 1;
                if *outstanding != 0 {
                    return;
                }
                screen.selection.choices_read = Default::default();
            }
            owner.poll_confirmation(&target).await;
        });
    }

    async fn poll_confirmation(&self, target: &SessionRef) {
        let mut pause = 1;
        loop {
            let live = {
                let state = self.lock();
                if !state
                    .selection
                    .confirmations
                    .get(target)
                    .is_some_and(Confirmation::blocks)
                    || state.connection.relay_closed()
                {
                    return;
                }
                state.focused.as_ref() == Some(target)
                    && state.connection.live()
                    && !state.is_closed(target)
                    && !state.is_archived(target)
            };
            if live {
                self.refresh_choices(target.clone(), true).await;
            }
            if !self
                .lock()
                .selection
                .confirmations
                .get(target)
                .is_some_and(Confirmation::blocks)
            {
                return;
            }
            self.clock
                .sleep_until(self.clock.now().after(Duration::from_secs(pause)))
                .await;
            pause = (pause * 2).min(30);
        }
    }

    pub(crate) async fn change_mode(
        &self,
        target: &SessionRef,
        tool: ClientTool,
    ) -> Result<SettingsChange, String> {
        let ticket = Arc::new(());
        let (escape, mut escaped) = oneshot::channel();
        let mac = self.session_mac(target);
        let owner = self.clone();
        let mut wait = Wait {
            owner: self,
            ticket: ticket.clone(),
            write: Some((
                target.clone(),
                Box::pin(async move { owner.router_tool::<SettingsChange>(tool, &mac).await }),
            )),
        };
        let revision = self.live_revision();
        {
            let mut screen = self.lock();
            screen
                .selection
                .confirmations
                .entry(target.clone())
                .and_modify(|entry| {
                    if matches!(entry, Confirmation::Unknown(_)) {
                        *entry = Confirmation::Sending;
                        return;
                    }
                    entry.unconfirmed();
                    if let Confirmation::Unconfirmed {
                        outstanding,
                        failure,
                        ..
                    } = entry
                    {
                        *failure = None;
                        *outstanding += 1;
                    }
                })
                .or_insert(Confirmation::Sending);
            screen.selection.change = Some(PendingChange {
                target: target.clone(),
                phase: Phase::Asked,
                escape: Some(escape),
                ticket,
            });
        }
        let start = self.clock.now();
        let mut slow = self.clock.sleep_until(start.after(Duration::from_secs(2)));
        let mut deadline = self.clock.sleep_until(start.after(Duration::from_secs(15)));
        let mut phase = Phase::Asked;
        while let Some((_, response)) = wait.write.as_mut() {
            tokio::select! {
                biased;
                _ = &mut escaped => {
                    wait.advance(Event::Escape)?;
                    return Err("Stopped waiting. Your prompt was not sent.".into());
                }
                _ = &mut deadline => {
                    wait.advance(Event::Expired)?;
                    return Err("The mode change wasn't confirmed. Your prompt is still here.".into());
                }
                result = response => {
                    wait.write=None;
                    let event=if result.as_ref().is_ok_and(|reply|reply.refused.is_none()){Event::Applied}else{Event::Rejected};
                    let accepted=result.is_ok() && wait.advance(event).is_ok() && {
                        let mut screen=self.lock();
                        if revision==screen.live_revision && screen.connection.live() && matches!(screen.selection.confirmations.get(target),Some(Confirmation::Sending)){
                            screen.selection.confirmations.remove(target);
                            true
                        }else{false}
                    };
                    if !accepted{
                        self.observe_change(target.clone(),async {});
                        return Err(result.err().unwrap_or_else(||"Mode not confirmed".into()));
                    }
                    return result;
                }
                _ = &mut slow, if phase==Phase::Asked => {
                    phase=wait.advance(Event::Slow)?;
                }
            }
        }
        Err("Mode not confirmed".into())
    }
}

#[cfg(test)]
#[path = "mode_table_test.rs"]
mod tests;
