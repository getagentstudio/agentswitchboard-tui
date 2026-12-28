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

pub(crate) struct PendingChange {
    target: SessionRef,
    phase: Phase,
    escape: Option<oneshot::Sender<()>>,
    ticket: Arc<()>,
}
struct Wait<'a> {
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
        let change = screen.selection.change.as_ref()?;
        (screen.focused.as_ref() == Some(&change.target) && change.phase == Phase::Waiting)
            .then_some("Waiting for the mode change · Esc to stop waiting")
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
    pub(crate) async fn change_mode(
        &self,
        target: &SessionRef,
        tool: ClientTool,
    ) -> Result<SettingsChange, String> {
        let ticket = Arc::new(());
        let (escape, mut escaped) = oneshot::channel();
        let wait = Wait {
            owner: self,
            ticket: ticket.clone(),
        };
        self.lock().selection.change = Some(PendingChange {
            target: target.clone(),
            phase: Phase::Asked,
            escape: Some(escape),
            ticket,
        });
        let start = self.clock.now();
        let mut slow = self.clock.sleep_until(start.after(Duration::from_secs(2)));
        let mut deadline = self.clock.sleep_until(start.after(Duration::from_secs(15)));
        let mac = self.session_mac(target);
        let owner = self.clone();
        let gate = self.lock().selection.choices_read.clone();
        let mut response =
            Box::pin(async move { owner.router_tool::<SettingsChange>(tool, &mac).await });
        let mut phase = Phase::Asked;
        loop {
            tokio::select! {
                biased;
                _ = &mut escaped => {
                    wait.advance(Event::Escape)?;
                    drop(wait);
                    // The Router may already be applying the setting. Only the
                    // original submit is cancelled. Observe the answer until
                    // the same deadline, unless a newer report supersedes it.
                    let owner=self.clone();
                    let target=target.clone();
                    tokio::spawn(async move {
                        let reply=tokio::select!{
                            biased;
                            _=deadline=>return,
                            reply=response=>reply,
                        };
                        let Ok(reply)=reply else{return};
                        let mut screen=owner.lock();
                        if screen.focused.as_ref()!=Some(&target)
                            || !Arc::ptr_eq(&gate,&screen.selection.choices_read)
                            || screen.selection.change.is_some(){return;}
                        let Some((_,mut caps))=screen.selection.current.clone().filter(|(t,_)|t==&target) else{return};
                        caps.current=reply.current;
                        screen.selection.choices_read=Default::default();
                        owner.install_choices(&mut screen,&target,caps,false);
                        drop(screen);
                        owner.invalidate_lists();
                        owner.notify_change();
                    });
                    return Err("Stopped waiting. Your prompt was not sent.".into());
                }
                _ = &mut deadline => {
                    wait.advance(Event::Expired)?;
                    return Err("The mode change wasn't confirmed. Your prompt is still here.".into());
                }
                result = &mut response => {
                    let event=if result.as_ref().is_ok_and(|reply|reply.refused.is_none()){Event::Applied}else{Event::Rejected};
                    wait.advance(event)?;
                    return result;
                }
                _ = &mut slow, if phase==Phase::Asked => {
                    phase=wait.advance(Event::Slow)?;
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "mode_table_test.rs"]
mod tests;
