use crate::{
    PluginAction, PluginHandle, SwitchboardPluginState, driving_status_surface::interrupt_turn,
};
use agentstudio_gateway_contract::session_contract::SessionRef;
use opencode_plugin_abi::{
    Host, Route, Setup, Toast, Variant,
    interact::{Bind, Handled, LayerScope},
};

// Match the host editor's double-press window.
const WINDOW_MS: u64 = 5000;
pub(crate) struct FirstPress {
    target: SessionRef,
    turn: String,
    at: u64,
}

pub(crate) fn reset_if_changed(host: &dyn Host, state: &SwitchboardPluginState) {
    let screen = state.snapshot();
    let mut ui = state.interaction();
    if let Some(first) = &ui.armed
        && (ui.reconnect.as_ref() == Some(&first.target)
            || screen.active.as_ref().is_none_or(|a| {
                a.target != first.target || a.running_turn_id.as_ref() != Some(&first.turn)
            }))
    {
        ui.armed = None;
        drop(ui);
        host.toast(Toast::new(
            Variant::Info,
            "Turn changed. Interrupt cancelled",
        ));
    }
}

fn press(host: &dyn Host, state: &SwitchboardPluginState, session: &str, now: u64) -> Handled {
    let screen = state.snapshot();
    let mut ui = state.interaction();
    let first = ui.armed.take();
    let Some(active) = screen
        .active
        .filter(|a| a.target.session_id == session && ui.reconnect.as_ref() != Some(&a.target))
    else {
        return Handled::Pass;
    };
    let Some(turn) = interrupt_turn(&active) else {
        return if active.running_turn_id.is_some() {
            Handled::Consume
        } else {
            Handled::Pass
        };
    };
    if ui
        .interrupted
        .as_ref()
        .is_some_and(|(t, id)| *t == active.target && id == turn)
    {
        return Handled::Consume;
    }
    if let Some(first) = first.filter(|p| {
        now.checked_sub(p.at)
            .is_some_and(|elapsed| elapsed < WINDOW_MS)
    }) {
        if first.target != active.target || turn != first.turn {
            drop(ui);
            host.toast(Toast::new(
                Variant::Info,
                "Turn changed. Interrupt cancelled",
            ));
        } else {
            ui.interrupted = Some((first.target.clone(), first.turn.clone()));
            drop(ui);
            state.send(PluginAction::Interrupt {
                target: first.target,
                turn_id: first.turn,
            });
            host.toast(Toast::new(Variant::Info, "stopping…"));
        }
    } else {
        ui.armed = Some(FirstPress {
            target: active.target.clone(),
            turn: turn.into(),
            at: now,
        });
        drop(ui);
        host.toast(Toast::new(Variant::Info, "Press again to interrupt"));
    }
    Handled::Consume
}

pub fn register(setup: &mut Setup<'_>, handle: PluginHandle) {
    let mut layer = crate::dialog_layout::layer(LayerScope::Composer, &[]);
    let mut key = Bind::new("escape", "interrupt");
    key.command = Some("session.interrupt".into());
    layer.keys.push(key);
    setup.layer(layer, move |host, _| {
        let state = handle.state();
        let Some(clock) = &state.clock else {
            return Handled::Pass;
        };
        if host.interactive()
            && host.mode().is_none()
            && host.composer().is_some_and(|c| c.focused)
            && let Route::Session { id } = host.route()
        {
            return press(host, state, &id, clock());
        }
        state.reset_interrupt();
        Handled::Pass
    });
}

#[cfg(test)]
#[path = "interrupt_gesture_test.rs"]
mod tests;
