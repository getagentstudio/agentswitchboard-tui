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
use opencode_plugin_abi::{Command, ComposerEdit, Host, Setup, interact::Handled};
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
    (RECONNECT, "Refresh · Reconnect"),
];

#[path = "command_status.rs"]
mod command_status;
use command_status::{command_label, pending, pollable};
pub(crate) use command_status::{stop_failed, stop_reason};
#[path = "pull_back_receipts.rs"]
mod pull_back_receipts;
pub(crate) use pull_back_receipts::{
    claim_pull_back, confirmed_pulled_back, confirmed_pulled_back_without_text,
};

pub(crate) fn insert_pull_back(
    host: &dyn Host,
    state: &SwitchboardPluginState,
    active: &ActiveSession,
    id: &str,
    text: &str,
) {
    return_writing(host, state, active, id, text, true);
}

fn return_writing(
    host: &dyn Host,
    state: &SwitchboardPluginState,
    active: &ActiveSession,
    id: &str,
    text: &str,
    pulled: bool,
) {
    if active.archived || state.interaction().restored_pull_backs.contains(id) {
        return;
    }
    let text = SanitizedText::sanitize(text).as_str().to_owned();
    if let Some(writer) = &state.return_writing {
        writer(&active.target, id, text);
        return;
    }
    let Some(editor) = host.composer() else {
        return;
    };
    let same_session = || {
        state
            .snapshot()
            .active
            .is_some_and(|a| a.target == active.target)
    };
    if !editor.focused || !editor.text.is_empty() || !same_session() {
        return;
    }
    let edit = if pulled {
        ComposerEdit::Insert { text: text.clone() }
    } else {
        ComposerEdit::Set { text: text.clone() }
    };
    host.edit_composer(edit);
    if host.composer().is_some_and(|editor| editor.text == text) && same_session() {
        claim_pull_back(state, id);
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
    if command.kind != CommandKind::Prompt || claimed_pull_backs.contains(&command.command_id) {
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
        | Life::Wire(
            Outcome::Waiting
            | Outcome::Staging
            | Outcome::InFlight
            | Outcome::Read
            | Outcome::UnknownCommand,
        ) => false,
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

struct Controls<'a> {
    active: &'a ActiveSession,
    turn: Option<&'a str>,
    restore: Option<(CommandKind, &'a str, &'a str)>,
}

impl<'a> Controls<'a> {
    fn read(active: &'a ActiveSession, state: &SwitchboardPluginState) -> Self {
        let ui = state.interaction();
        Self {
            active,
            turn: interrupt_turn(active).filter(|id| {
                active.connection.live()
                    && !ui
                        .interrupted
                        .as_ref()
                        .is_some_and(|(t, turn)| *t == active.target && turn == id)
            }),
            restore: active.commands.iter().rev().find_map(|command| {
                recoverable(command, &ui.restored_pull_backs)
                    .map(|text| (command.kind, command.command_id.as_str(), text))
            }),
        }
    }

    fn enabled(&self, name: &str) -> bool {
        if !self.active.connection.live() {
            return name == RECONNECT && !self.active.connection.relay_closed();
        }
        match name {
            STOP => self.turn.is_some(),
            RESTORE => self.restore.is_some(),
            CHECK => self.active.commands.iter().any(|c| pollable(&c.lifecycle)),
            LATEST => self.active.newer_trimmed,
            RECONNECT => self.active.newest_too_large && !self.active.connection.relay_closed(),
            _ => false,
        }
    }
}

use command_status::update_commands;

fn activate(host: &dyn Host, state: &SwitchboardPluginState, name: &str) -> Handled {
    let Some(active) = state.snapshot().active else {
        return Handled::Pass;
    };
    let controls = Controls::read(&active, state);
    if !controls.enabled(name) {
        return Handled::Pass;
    }
    state.begin_action();
    match name {
        STOP => {
            let Some(turn) = controls.turn else {
                return Handled::Pass;
            };
            let mut ui = state.interaction();
            ui.armed = None;
            ui.interrupted = Some((active.target.clone(), turn.into()));
            drop(ui);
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
                insert_pull_back(host, state, &active, id, text);
                return Handled::Consume;
            }
            Some((CommandKind::Prompt, id, text)) => {
                return_writing(host, state, &active, id, text, false);
            }
            _ => return Handled::Pass,
        },
        LATEST => state.send(PluginAction::JumpLatest(active.target)),
        RECONNECT if active.newest_too_large && active.connection.live() => {
            state.send(PluginAction::JumpLatest(active.target))
        }
        RECONNECT => state.send(PluginAction::Reconnect(active.target)),
        _ => return Handled::Pass,
    }
    update_commands(host, state);
    Handled::Consume
}

pub fn register(setup: &mut Setup<'_>, handle: PluginHandle) {
    let latest = handle.clone();
    setup.layer(
        crate::dialog_layout::layer(
            opencode_plugin_abi::interact::LayerScope::Global,
            &["ctrl+p"],
        ),
        move |host, event| {
            if crate::dialog_layout::key_name(event) == Some("ctrl+p") {
                // Refresh the palette before the host snapshots enabled commands.
                update_commands(host, latest.state());
            }
            Handled::Pass
        },
    );
    surface_budget::register(setup, handle.clone());
    for (name, title) in COMMANDS {
        let handler = handle.clone();
        let command = Command::new(name).title(title);
        let command = match name {
            RECONNECT => command.palette().slash("reconnect"),
            _ => command,
        };
        crate::navigation_actions::register_action(setup, command, move |host, _| {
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
        move |host, _| {
            let state = handle.state();
            crate::interrupt_gesture::reset_if_changed(host, state);
            update_commands(host, state);
        },
    );
}

#[path = "surface_budget.rs"]
mod surface_budget;

#[cfg(test)]
#[path = "driving_status_surface_test.rs"]
mod tests;
