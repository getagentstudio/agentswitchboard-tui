//! Home owns a pending Enter only while this draft and destination stay current.
use agstui_opencode_transport::{HomeTarget, READ_FAILED, SwitchboardTransport};
use opencode_tui::{Route, Tui, features::location};
use opentui::keymap::{Command, Disposer, Layer};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};

struct Pending {
    wait: Rc<crate::prompt_wait::PromptWait>,
    target: Option<HomeTarget>,
}
struct CarriedAgent {
    id: String,
    target: Option<HomeTarget>,
}
struct HomeSend {
    agent: RefCell<Option<CarriedAgent>>,
    handle: agstui_switchboard_plugin::PluginHandle,
    pending: RefCell<Option<Rc<Pending>>>,
    replaying: Cell<bool>,
}
type Hold = Rc<HomeSend>;

// A refresh can still expose the previous session's rows. Wait for
// Home's own list and require the host to have published the same agent.
fn apply_home_agent(ui: &Tui, source: &SwitchboardTransport, hold: &HomeSend) {
    if !matches!(&*ui.route(), Route::Home) || !source.home_is_current() {
        return;
    }
    let Some(agent) = hold.agent.take() else {
        return;
    };
    // A list refresh temporarily hides the destination. Wait for its
    // answer rather than treating a missing snapshot as a user choice.
    let target = source.home_target();
    if target.is_none() && source.prompt_loss_reason(None).is_none() {
        hold.agent.replace(Some(agent));
        return;
    }
    if agent.target.is_some() && agent.target != target {
        return;
    }
    match source.home_offers_agent(&agent.id) {
        Some(false) => {}
        Some(true)
            if ui
                .local
                .agents()
                .iter()
                .any(|row| row.id.as_str() == agent.id) =>
        {
            ui.local.set_agent(&agent.id);
        }
        _ => {
            hold.agent.replace(Some(agent));
        }
    }
}

fn enter(ui: &Tui, source: &Arc<SwitchboardTransport>, hold: &Hold) {
    if !matches!(&*ui.route(), Route::Home) {
        return;
    }
    let Some(text) = ui.textarea.borrow().as_ref().map(|area| area.text()) else {
        ui.toasts.error(READ_FAILED);
        return;
    };
    if text.trim().is_empty() {
        return;
    }
    if let Some(reason) = source.prompt_loss_reason(None) {
        ui.toasts.error(reason);
        return;
    }
    let target = source.home_target();
    if hold
        .pending
        .borrow()
        .as_ref()
        .is_some_and(|held| held.wait.active() && held.wait.text == text && held.target == target)
    {
        return;
    }
    let route = ui.route();
    let epoch = crate::composer_navigation::edit_epoch(ui);
    let pending = Rc::new(Pending {
        wait: crate::prompt_wait::PromptWait::begin(ui, source, &hold.handle, text),
        target,
    });
    hold.pending.replace(Some(pending.clone()));
    let mut at = location::active(ui);
    if let Some(folder) = source.start_folder() {
        at.directory = folder;
    }
    let reads = source
        .home_is_current()
        .then(|| SwitchboardTransport::read_home_choices(&ui.data, &at));
    let waiting = reads.is_none();
    let owner = source.clone();
    let ready = async move {
        match reads {
            Some(reads) => reads.await,
            None => owner.wait_for_home().await,
        }
    };
    let window = ui.weak();
    let source = source.clone();
    let hold = hold.clone();
    ui.app.spawn(ready, move |_, complete| {
        if !hold
            .pending
            .borrow()
            .as_ref()
            .is_some_and(|active| Rc::ptr_eq(active, &pending))
        {
            return;
        }
        hold.pending.take();
        if !pending.wait.finish() {
            return;
        }
        let Some(ui) = window.upgrade() else { return };
        if !matches!(&*ui.route(), Route::Home) || ui.dialogs.is_open() {
            return;
        }
        let Some(text) = ui.textarea.borrow().as_ref().map(|area| area.text()) else {
            ui.toasts.error(READ_FAILED);
            return;
        };
        // Resolving the first folder remounts Home and creates a new buffer.
        // Epochs are comparable only within the original editor.
        if text != pending.wait.text
            || (Rc::ptr_eq(&route, &ui.route())
                && (epoch.is_none() || epoch != crate::composer_navigation::edit_epoch(&ui)))
        {
            return;
        }
        if let Some(reason) = source.prompt_loss_reason(None) {
            ui.toasts.error(reason);
            return;
        }
        if let Some(target) = &pending.target
            && source.home_target().as_ref() != Some(target)
        {
            if source.home_target().is_none() {
                ui.toasts.error(
                    source
                        .catalog_notice()
                        .unwrap_or_else(|| READ_FAILED.into()),
                );
            }
            return;
        }
        if !complete || source.catalog_notice().is_some() {
            ui.toasts.error(
                source
                    .catalog_notice()
                    .unwrap_or_else(|| READ_FAILED.into()),
            );
            source.retry_home_catalog();
            return;
        }
        if waiting || !source.home_is_current() {
            // Re-read Home's choices only after the old focus has released them.
            enter(&ui, &source, &hold);
            return;
        }
        if let Some(folder) = source.start_folder()
            && folder != at.directory
        {
            // The options just supplied the first folder.
            enter(&ui, &source, &hold);
            return;
        }
        if at != location::active(&ui) {
            location::navigate_home(&ui, Some(at));
        }
        apply_home_agent(&ui, &source, &hold);
        if ui.local.catalog_ready() && ui.local.agent().is_some() && ui.local.selection().is_some()
        {
            hold.replaying.set(true);
            crate::prompt_delivery::Delivery::Submit.replay(&ui);
            hold.replaying.set(false);
        } else {
            ui.toasts.error(READ_FAILED);
        }
    });
}

pub(super) fn install(
    tui: &Tui,
    transport: Arc<SwitchboardTransport>,
    handle: agstui_switchboard_plugin::PluginHandle,
) -> (Disposer, Disposer, [Disposer; 2], Disposer) {
    let hold = Rc::new(HomeSend {
        handle,
        agent: Default::default(),
        pending: Default::default(),
        replaying: Default::default(),
    });
    let window = tui.weak();
    let cancel = hold.clone();
    let leave = tui.keymap.keymap().on_state(move || {
        if window
            .upgrade()
            .is_none_or(|ui| !matches!(&*ui.route(), Route::Home))
        {
            cancel.pending.take();
            cancel.agent.take();
        } else if window.upgrade().is_some_and(|ui| ui.dialogs.is_open()) {
            cancel.agent.take();
        }
    });
    let window = tui.weak();
    let source = transport.clone();
    let carry = hold.clone();
    let catalog = tui.local.subscribe(move || {
        if let Some(ui) = window.upgrade() {
            apply_home_agent(&ui, &source, &carry);
        }
    });
    // A lost relay cannot finish the list reads. A changed destination no
    // longer owns the send. Neither depends on the metadata deadline.
    let window = tui.weak();
    let pending = hold.clone();
    let source = transport.clone();
    tui.app
        .on_message(move |_, _: &crate::desktop_actions::Refresh| {
            let Some(ui) = window.upgrade() else { return };
            apply_home_agent(&ui, &source, &pending);
            if pending.pending.borrow().is_none() {
                return;
            }
            let reason = source.prompt_loss_reason(None);
            let current = source.home_target();
            let cancelled = pending.pending.borrow_mut().take_if(|send| {
                reason.is_some()
                    || send
                        .target
                        .as_ref()
                        .zip(current.as_ref())
                        .is_some_and(|(before, now)| before != now)
            });
            if let Some(send) = cancelled
                && send.wait.finish()
                && !source.relay_is_closed()
                && let Some(reason) = reason
                && matches!(&*ui.route(), Route::Home)
                && !ui.dialogs.is_open()
            {
                ui.toasts.error(reason);
            }
        });
    // On Home there is no running turn. Queue does what Enter would do,
    // including selection when a completion list owns Enter.
    let start = transport.clone();
    let pending = hold.clone();
    let gate = crate::prompt_delivery::bind(
        tui,
        4,
        |ui| {
            matches!(&*ui.route(), Route::Home)
                && ui
                    .textarea
                    .borrow()
                    .as_ref()
                    .is_some_and(|area| area.text() != "/folder")
        },
        move |ui, _| {
            if pending.replaying.get() {
                return false;
            }
            if ui.keymap.mode() == "autocomplete" {
                ui.keymap.dispatch("prompt.autocomplete.select", None);
            } else if start.needs_workspace() {
                ui.keymap.dispatch("switchboard.start.choose", None);
            } else {
                enter(ui, &start, &pending);
            }
            true
        },
    );
    let window = tui.weak();
    let choice = hold.clone();
    let destination = transport.clone();
    let mut commands =
        Layer::new()
            .priority(4)
            .command(Command::new("switchboard.start.submit", move |_| {
                if let Some(ui) = window.upgrade() {
                    enter(&ui, &transport, &hold);
                }
            }));
    // Preserve the host's bindings and metadata. A keyboard or named cycle
    // is an explicit choice even when it doesn't open a dialog.
    for name in ["agent.cycle", "agent.cycle.reverse"] {
        let preference = choice.clone();
        let window = tui.weak();
        let catalog = destination.clone();
        let action = Command::new(name, move |_| {
            preference.agent.take();
            let Some(ui) = window.upgrade() else {
                return false;
            };
            let choices = ui.local.agents();
            let Some(current) = ui.local.agent() else {
                return false;
            };
            let Some(index) = choices.iter().position(|item| item.id == current.id) else {
                return false;
            };
            let step = if name == "agent.cycle" {
                1
            } else {
                choices.len() - 1
            };
            let next = (index + step) % choices.len();
            if !choices
                .get(next)
                .is_some_and(|choice| catalog.mode_requires_approval(choice.id.as_str()))
            {
                return false;
            }
            if catalog.catalog_notice().is_some() {
                return false;
            }
            for distance in 2..=choices.len() {
                if let Some(choice) = choices.get((index + step * distance) % choices.len())
                    && !catalog.mode_requires_approval(choice.id.as_str())
                {
                    ui.local.set_agent(choice.id.as_str());
                    break;
                }
            }
            true
        });
        commands = commands.command(crate::host_commands::replace(tui, action));
    }
    // The host's clear command copies the previous session model into
    // Home. Keep its navigation and tab policy without copying that choice.
    for (command, close) in [("session.new", false), ("session.clear", true)] {
        let window = tui.weak();
        let carry = choice.clone();
        let home = destination.clone();
        let action = Command::new(command, move |_| {
            if let Some(ui) = window.upgrade() {
                carry.agent.take();
                if let Some(id) = crate::host_commands::new_session(&ui, close, home.start_folder())
                {
                    carry.agent.replace(Some(CarriedAgent {
                        id,
                        target: home.home_target(),
                    }));
                    apply_home_agent(&ui, &home, &carry);
                }
            }
        });
        commands = commands.command(crate::host_commands::replace(tui, action));
    }
    (
        leave,
        catalog,
        gate,
        tui.keymap.keymap().register_layer(commands),
    )
}
