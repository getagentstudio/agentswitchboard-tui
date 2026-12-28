//! Stop only the turn that was named when the confirmation opened.
use crate::{
    ActiveSession, PluginAction, PluginHandle, SwitchboardPluginState,
    dialog_layout::{self, Grid, key_name},
    driving_status_surface::interrupt_turn,
};
use agentstudio_gateway_contract::session_contract::SessionRef;
use opencode_plugin_abi::{
    ComposerEdit, Host, Setup,
    interact::{Button, Event, Handled, LayerScope, PointerKind},
    v2::{Node, Place, Surface},
};

const NAME: &str = "switchboard.confirm_stop";
#[derive(Clone, Copy, PartialEq)]
enum Choice {
    Stop,
    Cancel,
}
pub(crate) struct StopConfirmation {
    target: SessionRef,
    turn: String,
    revision: u64,
    since: Option<u64>,
    selected: Option<Choice>,
    hint: &'static str,
}
pub fn open(host: &dyn Host, state: &SwitchboardPluginState, active: &ActiveSession, turn: &str) {
    state.interaction().stop = Some(StopConfirmation {
        target: active.target.clone(),
        turn: turn.into(),
        revision: active.live_revision,
        since: None,
        selected: None,
        hint: "← → choose · Esc close",
    });
    dialog_layout::open(host, NAME);
}
fn paint(state: &SwitchboardPluginState, grid: Grid<'_>) -> Node {
    let mut ui = state.interaction();
    let Some(stop) = &mut ui.stop else {
        return Node::column(vec![]).with_id(NAME);
    };
    if let Some(clock) = &state.clock {
        stop.since.get_or_insert_with(clock);
    }
    let row = |choice, id: &str, label: &str| {
        let marker = if stop.selected == Some(choice) {
            "> "
        } else {
            "  "
        };
        dialog_layout::tappable(
            id,
            grid.row(format!("{id}-label"), &format!("{marker}{label}"), true),
        )
    };
    Node::column(vec![
        grid.row("title", "Stop this turn?", true),
        row(Choice::Stop, "stop", "Stop"),
        row(Choice::Cancel, "cancel", "Cancel"),
        grid.row("hint", stop.hint, false),
    ])
    .with_id(NAME)
}
fn input(host: &dyn Host, state: &SwitchboardPluginState, event: &Event) -> Handled {
    if matches!(event, Event::Closed { .. }) {
        state.interaction().stop = None;
        return Handled::Pass;
    }
    if let Some(text) = crate::approval_visibility::printable(event) {
        state.interaction().stop = None;
        dialog_layout::close(host, NAME);
        host.edit_composer(ComposerEdit::Insert { text });
        return Handled::Consume;
    }
    let mut ui = state.interaction();
    let Some(stop) = &mut ui.stop else {
        return Handled::Pass;
    };
    let Some(since) = stop.since else {
        return Handled::Pass;
    };
    let pick = match event {
        Event::Pointer(p) if p.kind == PointerKind::Down && p.button == Some(Button::Left) => {
            match p.node.as_str() {
                "stop" => Some(Choice::Stop),
                "cancel" => Some(Choice::Cancel),
                _ => None,
            }
        }
        _ => match key_name(event) {
            Some("up" | "left" | "down" | "right") => Some(match stop.selected {
                Some(Choice::Stop) => Choice::Cancel,
                Some(Choice::Cancel) => Choice::Stop,
                None if matches!(key_name(event), Some("left" | "up")) => Choice::Cancel,
                None => Choice::Stop,
            }),
            Some("enter") => None,
            _ => return Handled::Pass,
        },
    };
    if let Some(choice) = pick {
        stop.selected = Some(choice);
        stop.hint = "Enter confirm · Esc close";
    } else if key_name(event) == Some("enter") {
        if let Some(choice) = stop.selected {
            if state
                .clock
                .as_ref()
                .is_none_or(|now| now().saturating_sub(since) < 700)
            {
                return Handled::Consume;
            }
            let Some(decision) = ui.stop.take() else {
                return Handled::Consume;
            };
            drop(ui);
            dialog_layout::close(host, NAME);
            if choice == Choice::Stop
                && let Some(active) = state.snapshot().active
                && active.connection.live()
                && active.live_revision == decision.revision
                && active.target == decision.target
                && interrupt_turn(&active) == Some(decision.turn.as_str())
            {
                let mut ui = state.interaction();
                if ui.interrupted.as_ref().is_some_and(|(target, turn)| {
                    *target == decision.target && *turn == decision.turn
                }) {
                    return Handled::Consume;
                }
                ui.interrupted = Some((decision.target.clone(), decision.turn.clone()));
                drop(ui);
                state.send(PluginAction::Interrupt {
                    target: decision.target,
                    turn_id: decision.turn,
                });
            }
            return Handled::Consume;
        }
        stop.hint = "Choose first · Esc close";
    }
    drop(ui);
    state.refresh();
    Handled::Consume
}
pub fn register(setup: &mut Setup<'_>, handle: PluginHandle) {
    let view = handle.clone();
    let mut keys = dialog_layout::layer(
        LayerScope::Surface,
        &["left", "right", "up", "down", "enter"],
    );
    keys.any = true;
    keys.paste = true;
    setup.surface(
        Surface::new(NAME, Place::Dialog(NAME.into()), move |screen| {
            paint(view.state(), Grid::dialog(screen))
        })
        .layers(vec![keys])
        .on(move |host, event| input(host, handle.state(), event)),
    );
}
