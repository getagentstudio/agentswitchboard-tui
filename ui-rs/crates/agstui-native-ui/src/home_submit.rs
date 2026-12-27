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
struct HomeSend {
    handle: agstui_switchboard_plugin::PluginHandle,
    pending: RefCell<Option<Rc<Pending>>>,
    replaying: Cell<bool>,
}
type Hold = Rc<HomeSend>;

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
    let target = source.home_target();
    if hold
        .pending
        .borrow()
        .as_ref()
        .is_some_and(|held| held.wait.active() && held.wait.text == text && held.target == target)
    {
        return;
    }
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
        if text != pending.wait.text {
            return;
        }
        if pending
            .target
            .as_ref()
            .is_some_and(|target| Some(target) != source.home_target().as_ref())
        {
            ui.toasts.error(READ_FAILED);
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
) -> (Disposer, [Disposer; 2], Disposer) {
    let hold = Rc::new(HomeSend {
        handle,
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
    let mut commands =
        Layer::new()
            .priority(4)
            .command(Command::new("switchboard.start.submit", move |_| {
                if let Some(ui) = window.upgrade() {
                    enter(&ui, &transport, &hold);
                }
            }));
    // The host's clear command copies the previous session model into
    // Home. Keep its navigation and tab policy without copying that choice.
    for (command, close) in [("session.new", false), ("session.clear", true)] {
        let window = tui.weak();
        let action = Command::new(command, move |_| {
            if let Some(ui) = window.upgrade() {
                crate::host_commands::new_session(&ui, close);
            }
        });
        commands = commands.command(crate::host_commands::replace(tui, action));
    }
    (leave, gate, tui.keymap.keymap().register_layer(commands))
}
