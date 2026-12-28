use crate::approval_dialog_surface;
use crate::{ActiveSession, PluginAction, PluginHandle, SwitchboardPluginState};
use agentstudio_gateway_contract::local_approval_wire::NO_APPROVAL_SOURCE;
use agentstudio_gateway_contract::session_command_wire::{
    CommandRefusalCause, SessionCommandOutcome as Outcome, SessionCommandStatusArguments,
};
use agstui_driving_core::{
    ApprovalListState, CommandKind, CommandLifecycle as Life, TrackedCommand,
};
use agstui_projection::SanitizedText;
use opencode_plugin_abi::{
    Action, Click, Command, ComposerEdit, Host, Node, Placement, Render, Setup, Span,
    interact::Handled,
    v2::{self, Place, Surface},
};
use std::collections::BTreeSet;

pub const LATEST: &str = "switchboard.jump_latest";
const STOP: &str = "switchboard.interrupt";
const CHECK: &str = "switchboard.check_status";
const RESTORE: &str = "switchboard.restore_composer";
const RECONNECT: &str = "switchboard.reconnect";
const COMMANDS: [(&str, &str); 5] = [
    (STOP, "Interrupt turn"),
    (CHECK, "Check status"),
    (RESTORE, "Restore composer"),
    (LATEST, "Reload live tail"),
    (RECONNECT, "Reconnect"),
];

fn label(lifecycle: &Life, compact: bool) -> &'static str {
    let (full, short) = match lifecycle {
        Life::Submitting => ("Sending…", "Sending"),
        Life::UncertainTransport { .. } => ("Connection uncertain", "Uncertain"),
        Life::Wire(outcome) => match outcome {
            Outcome::Waiting => ("Queued", "Queued"),
            Outcome::InFlight => ("Running", "Running"),
            Outcome::Staging => ("Preparing…", "Prep"),
            Outcome::CheckingStatus => ("Checking status…", "Checking"),
            Outcome::Unknown { .. } => ("Status unknown", "Unknown"),
            Outcome::CannotTellYet => ("Status pending", "Pending"),
            Outcome::Unreachable => ("Offline", "Offline"),
            Outcome::UnknownCommand => ("Command not found", "Unknown ID"),
            Outcome::NotTaken { .. } => ("Not sent", "Not sent"),
            Outcome::OnRecord { .. } => ("Ready", "Ready"),
            Outcome::NotAdmitted => ("Session not admitted", "Not admitted"),
            Outcome::Refused { reason } => (
                match reason {
                    CommandRefusalCause::NotAdmitted => "Refused: session not admitted",
                    CommandRefusalCause::BadRequest => "Refused: invalid request",
                    CommandRefusalCause::TicketRequired => "Refused: ticket required",
                    CommandRefusalCause::NoRoom => "Refused: queue full",
                    CommandRefusalCause::IdentityNotCurrent => {
                        "Refused: identity no longer current"
                    }
                },
                "Refused",
            ),
            Outcome::Cancelled => ("Cancelled", "Cancelled"),
            Outcome::Read => ("Read", "Read"),
        },
    };
    if compact { short } else { full }
}

fn pollable(lifecycle: &Life) -> bool {
    matches!(
        lifecycle,
        Life::UncertainTransport { .. }
            | Life::Wire(Outcome::Unknown { .. } | Outcome::CannotTellYet | Outcome::Unreachable)
    )
}

fn pending(life: &Life) -> bool {
    pollable(life)
        || matches!(
            life,
            Life::Submitting
                | Life::Wire(
                    Outcome::Waiting
                        | Outcome::InFlight
                        | Outcome::Staging
                        | Outcome::CheckingStatus
                )
        )
}

fn command_label(command: &TrackedCommand, running: bool, compact: bool) -> String {
    if matches!(command.lifecycle, Life::Wire(Outcome::OnRecord { .. })) {
        let ending = command
            .router_reply
            .as_ref()
            .and_then(|value| value.get("ending"));
        let kind = ending.and_then(|value| value.get("kind")?.as_str());
        if running {
            return "Running".into();
        }
        if kind == Some("queued") {
            return "Queued".into();
        }
    }
    label(&command.lifecycle, compact).into()
}

fn recorded_pull_back(command: &TrackedCommand) -> Option<&str> {
    if command.kind != CommandKind::PullBack
        || !matches!(command.lifecycle, Life::Wire(Outcome::OnRecord { .. }))
    {
        return None;
    }
    // A recorded refusal is also OnRecord.
    if let Some(reply) = &command.router_reply {
        let ending = reply.get("ending")?;
        if ending.get("kind")?.as_str()? != "queueChanged"
            || ending.pointer("/change/kind")?.as_str()? != "pulledBack"
        {
            return None;
        }
    }
    Some(&command.command_id)
}

pub(crate) fn confirmed_pulled_back(command: &TrackedCommand) -> Option<(&str, &str)> {
    let text = command.returned_text.as_deref()?;
    command.router_reply.as_ref()?;
    Some((recorded_pull_back(command)?, text))
}

pub(crate) fn confirmed_pulled_back_without_text(command: &TrackedCommand) -> Option<&str> {
    if command.kind != CommandKind::PullBack
        || !matches!(command.lifecycle, Life::Wire(Outcome::OnRecord { .. }))
        || command.returned_text.is_some()
    {
        return None;
    }
    let reply = command.router_reply.as_ref()?;
    let pulled_back_submit = reply.pointer("/ending/kind").and_then(|v| v.as_str())
        == Some("queueChanged")
        && reply
            .pointer("/ending/change/kind")
            .and_then(|v| v.as_str())
            == Some("pulledBack");
    let ended_status = reply.get("kind").and_then(|v| v.as_str()) == Some("answered")
        && reply.pointer("/outcome/kind").and_then(|v| v.as_str()) == Some("onRecord")
        && reply.pointer("/outcome/standing").and_then(|v| v.as_str()) == Some("ended");
    (pulled_back_submit || ended_status).then_some(command.command_id.as_str())
}

// Fetch, wake and manual restore compete for one claim. Drop the lock before calling the host.
pub(crate) fn claim_pull_back(state: &SwitchboardPluginState, command_id: &str) -> bool {
    state
        .interaction()
        .restored_pull_backs
        .insert(command_id.to_owned())
}

pub(crate) fn insert_pull_back(
    host: &dyn Host,
    state: &SwitchboardPluginState,
    id: &str,
    text: &str,
) {
    if claim_pull_back(state, id) {
        host.edit_composer(ComposerEdit::Insert {
            text: SanitizedText::sanitize(text).as_str().into(),
        });
        update_commands(host, state);
    }
}

fn recoverable<'a>(
    command: &'a TrackedCommand,
    claimed_pull_backs: &BTreeSet<String>,
) -> Option<&'a str> {
    if let Some((id, text)) = confirmed_pulled_back(command) {
        return (!claimed_pull_backs.contains(id)).then_some(text);
    }
    if command.kind != CommandKind::Prompt {
        return None;
    }
    let failed = match &command.lifecycle {
        Life::Wire(Outcome::OnRecord { .. }) => {
            command.router_reply.as_ref().is_some_and(|reply| {
                !matches!(
                    reply.pointer("/ending/kind").and_then(|v| v.as_str()),
                    Some("received" | "queued" | "started" | "steered" | "stopRequested")
                )
            })
        }
        Life::Submitting
        | Life::Wire(Outcome::Waiting | Outcome::Staging | Outcome::InFlight | Outcome::Read) => {
            false
        }
        _ => true,
    };
    command.returned_text.as_deref().filter(|_| failed)
}

pub(crate) fn interrupt_turn(active: &ActiveSession) -> Option<&str> {
    let turn = active
        .running_turn_id
        .as_deref()
        .filter(|id| !id.is_empty())?;
    let busy = active.commands.iter().any(|c| {
        c.kind == CommandKind::Interrupt
            && c.turn_id.as_deref() == Some(turn)
            && pending(&c.lifecycle)
    });
    (!busy).then_some(turn)
}

fn loss_rows(ms: u64, closed: bool) -> Vec<Node> {
    use agstui_projection::router_reason_words;
    let line = if closed {
        router_reason_words::relay_lost(ms)
    } else {
        router_reason_words::lost(ms)
    };
    let mut rows = Vec::new();
    let mut rest = line.as_str();
    while let Some((first, second)) = rest.split_once(". ") {
        rows.push(Node::text([Span::new(format!("{first}.")).bold()]));
        rest = second;
        if !closed {
            break;
        }
    }
    rows.push(Node::text([Span::new(rest).bold()]));
    rows
}

struct Controls<'a> {
    active: &'a ActiveSession,
    turn: Option<&'a str>,
    restore: Option<(CommandKind, &'a str, &'a str)>,
    reconnect: bool,
}

impl<'a> Controls<'a> {
    fn read(active: &'a ActiveSession, state: &SwitchboardPluginState) -> Self {
        let ui = state.interaction();
        Self {
            active,
            turn: interrupt_turn(active).filter(|id| {
                ui.reconnect.as_ref() != Some(&active.target)
                    && !ui
                        .interrupted
                        .as_ref()
                        .is_some_and(|(t, turn)| *t == active.target && turn == id)
            }),
            restore: active.commands.iter().rev().find_map(|command| {
                recoverable(command, &ui.restored_pull_backs)
                    .map(|text| (command.kind, command.command_id.as_str(), text))
            }),
            reconnect: ui.reconnect.as_ref() == Some(&active.target),
        }
    }

    fn enabled(&self, name: &str) -> bool {
        if self.active.lost_at_ms.is_some() {
            return name == RECONNECT && !self.active.relay_closed;
        }
        match name {
            STOP => self.turn.is_some(),
            RESTORE => self.restore.is_some(),
            CHECK => self.active.commands.iter().any(|c| pollable(&c.lifecycle)),
            LATEST => self.active.newer_trimmed,
            RECONNECT => self.reconnect && !self.active.relay_closed,
            _ => false,
        }
    }

    fn approval_label(&self) -> Option<&'static str> {
        if self.active.lost_at_ms.is_some() || self.active.approvals_fenced || self.reconnect {
            return None;
        }
        let slot = self.active.approvals.as_ref()?;
        match &slot.state {
            ApprovalListState::Unavailable { reason, .. }
                if self.active.lost_at_ms.is_none() && reason != NO_APPROVAL_SOURCE =>
            {
                Some("F7 Requests not readable")
            }
            ApprovalListState::Ready { items, .. } if !items.is_empty() => {
                Some("F7 Review requests")
            }
            ApprovalListState::Unknown
            | ApprovalListState::Unavailable { .. }
            | ApprovalListState::Ready { .. } => None,
        }
    }

    fn actions(&self) -> Render {
        let mut rows = Vec::new();
        if let Some(ms) = self.active.lost_at_ms {
            rows.extend(loss_rows(ms, self.active.relay_closed));
        }
        if let Some(label) = self.approval_label() {
            rows.push(
                Node::text([Span::new(label).bold().underline()])
                    .on_click(Click::new(Action::command(approval_dialog_surface::NAME))),
            );
        }
        for (name, title) in COMMANDS {
            if self.enabled(name) {
                let title = if name == RECONNECT {
                    "Refresh · Reconnect"
                } else {
                    title
                };
                rows.push(
                    Node::text([Span::new(title).underline()])
                        .on_click(Click::new(Action::command(name))),
                );
            }
        }
        if rows.is_empty() {
            Render::Hide
        } else {
            Render::Show(Node::column(rows))
        }
    }
}

fn update_commands(host: &dyn Host, state: &SwitchboardPluginState) {
    let screen = state.snapshot();
    let controls = screen
        .active
        .as_ref()
        .map(|active| Controls::read(active, state));
    for (name, _) in COMMANDS {
        host.set_enabled(name, controls.as_ref().is_some_and(|c| c.enabled(name)));
    }
}

fn activate(host: &dyn Host, state: &SwitchboardPluginState, name: &str) -> Handled {
    let Some(active) = state.snapshot().active else {
        return Handled::Pass;
    };
    let controls = Controls::read(&active, state);
    if !controls.enabled(name) {
        return Handled::Pass;
    }
    match name {
        STOP => {
            let Some(turn) = controls.turn else {
                return Handled::Pass;
            };
            state.interaction().interrupted = Some((active.target.clone(), turn.into()));
            state.send(PluginAction::Interrupt {
                target: active.target.clone(),
                turn_id: turn.into(),
            });
        }
        CHECK => {
            for command in active.commands.iter().filter(|c| pollable(&c.lifecycle)) {
                state.send(PluginAction::CheckCommandStatus(
                    SessionCommandStatusArguments {
                        target: active.target.clone(),
                        command_id: command.command_id.clone(),
                    },
                ));
            }
        }
        RESTORE => match controls.restore {
            Some((CommandKind::PullBack, id, text)) => {
                insert_pull_back(host, state, id, text);
                return Handled::Consume;
            }
            Some((CommandKind::Prompt, _, text)) => {
                host.edit_composer(ComposerEdit::Set {
                    text: SanitizedText::sanitize(text).as_str().into(),
                });
            }
            _ => return Handled::Pass,
        },
        LATEST => state.send(PluginAction::JumpLatest(active.target)),
        RECONNECT => state.send(PluginAction::Reconnect(active.target)),
        _ => return Handled::Pass,
    }
    update_commands(host, state);
    Handled::Consume
}

pub fn register(setup: &mut Setup<'_>, handle: PluginHandle) {
    // Setup::slot accepts first-generation nodes. Keep its clickable actions
    // beside a keyed v2 claim for the changing command label.
    let status = handle.clone();
    let slot = Placement::append("session.composer.top");
    setup.surface(Surface::new(
        "switchboard.status",
        Place::Slot(slot.clone()),
        move |view| {
            let id = view
                .input
                .slot
                .as_ref()
                .and_then(|slot| slot.session_id.as_ref());
            let active = status.state().snapshot().active.filter(|a| {
                a.lost_at_ms.is_none()
                    && !a.turn_unresolved
                    && id.is_none_or(|id| *id == a.target.session_id)
            });
            let Some(mut active) = active else {
                return v2::Node::column(vec![])
                    .with_id("switchboard.status")
                    .visible(false);
            };
            // Only the panel presents side-chat progress. Keep the command book intact.
            active
                .commands
                .retain(|c| !matches!(c.kind, CommandKind::SideChat | CommandKind::CloseSideChat));
            let Some(command) = active.commands.last() else {
                if active.running_turn_id.is_some() {
                    return status_line("Running".into());
                }
                return v2::Node::column(vec![])
                    .with_id("switchboard.status")
                    .visible(false);
            };
            let cols = if view.input.width > 0 {
                view.input.width
            } else {
                view.read.info().size.0
            };
            let lifecycle = active
                .commands
                .iter()
                .rev()
                .find(|c| {
                    c.kind == CommandKind::Interrupt
                        && c.turn_id == active.running_turn_id
                        && pending(&c.lifecycle)
                })
                .map_or_else(
                    || command_label(command, active.running_turn_id.is_some(), cols <= 48),
                    |c| {
                        if pollable(&c.lifecycle) {
                            "stopping… (not confirmed)".into()
                        } else {
                            "stopping…".into()
                        }
                    },
                );
            if lifecycle == "Queued"
                && (!active.waiting_prompts.is_empty() || active.unreadable_waiting.is_some())
            {
                return v2::Node::column(vec![])
                    .with_id("switchboard.status")
                    .visible(false);
            }
            let count = active
                .commands
                .iter()
                .filter(|c| pending(&c.lifecycle))
                .count();
            let text = if count > 1 {
                format!("{lifecycle} · {count} pending")
            } else {
                lifecycle
            };
            status_line(text)
        },
    ));
    let source = handle.clone();
    setup.slot(slot, move |_, input, _| {
        let Some(active) = source.state().snapshot().active else {
            return Render::Hide;
        };
        if input
            .session_id
            .as_ref()
            .is_some_and(|id| *id != active.target.session_id)
        {
            return Render::Hide;
        }
        Controls::read(&active, source.state()).actions()
    });
    let files = handle.clone();
    setup.slot(
        Placement::append("session.composer.top"),
        move |read, input, _| {
            if let Some(line) = files
                .state()
                .prompt_wait_line(input.session_id.as_deref(), read.info().size.0)
            {
                return Render::Show(Node::text([Span::new(line).bold()]));
            }
            let screen = files.state().snapshot();
            if let Some(reason) = screen.send_block
                && screen.active.as_ref().is_some_and(|a| {
                    input
                        .session_id
                        .as_ref()
                        .is_none_or(|id| *id == a.target.session_id)
                })
            {
                return Render::Show(Node::column(
                    reason
                        .split_inclusive(". ")
                        .map(|line| Node::text([Span::new(line.trim_end().to_owned()).bold()]))
                        .collect(),
                ));
            }
            if let Some(line) = screen.file_line
                && screen.active.is_some_and(|a| {
                    input
                        .session_id
                        .as_ref()
                        .is_none_or(|id| *id == a.target.session_id)
                })
            {
                return Render::Show(Node::text([Span::new(
                    SanitizedText::sanitize(&line).as_str(),
                )
                .bold()]));
            }
            Render::Hide
        },
    );
    let home = handle.clone();
    setup.slot(Placement::append("home.footer"), move |read, _, _| {
        let screen = home.state().snapshot();
        if let Some(at) = screen.closed_relay_at_ms {
            Render::Show(Node::column(loss_rows(at, true)))
        } else if let Some(line) = home.state().prompt_wait_line(None, read.info().size.0) {
            Render::Show(Node::text([Span::new(line).bold()]))
        } else if let Some(label) = screen.start_location {
            Render::Show(Node::text([Span::new(label)]))
        } else {
            Render::Hide
        }
    });
    for (name, title) in COMMANDS {
        let handler = handle.clone();
        setup.command(Command::new(name).title(title).palette(), move |host, _| {
            handler.state().begin_action();
            activate(host, handler.state(), name)
        });
    }
    update_commands(setup.host(), handle.state());
    let wake = handle.clone();
    setup.on_wake(move |host| update_commands(host, wake.state()));
    setup.on_event(
        &[
            "switchboard.observation.restored",
            "switchboard.events.lagged",
            "switchboard.observation.ended",
            "switchboard.transcript.stale",
            "switchboard.turn.changed",
        ],
        move |host, event| {
            let state = handle.state();
            if event.tag() == "switchboard.observation.restored"
                && let Some(active) = state.snapshot().active
                && active.lost_at_ms.is_none()
            {
                state.finish_reconnect(&active.target);
            }
            if matches!(
                event.tag(),
                "switchboard.events.lagged"
                    | "switchboard.observation.ended"
                    | "switchboard.transcript.stale"
            ) && let Some(active) = state.snapshot().active
            {
                let session = match event {
                    opencode_plugin_abi::types::V2Event::Unknown(value) => {
                        value.pointer("/data/sessionID").and_then(|v| v.as_str())
                    }
                    _ => None,
                };
                if session.is_none_or(|id| id == active.target.session_id) {
                    state.interaction().reconnect = Some(active.target);
                }
            }
            crate::interrupt_gesture::reset_if_changed(host, state);
            update_commands(host, state);
        },
    );
}

fn status_line(text: String) -> v2::Node {
    v2::Node::column(vec![
        v2::Node::text([Span::new(text).bold()]).with_id("lifecycle"),
    ])
    .with_id("switchboard.status")
}

#[cfg(test)]
#[path = "driving_status_surface_test.rs"]
mod tests;
