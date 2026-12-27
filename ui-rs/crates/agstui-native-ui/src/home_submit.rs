//! Home owns a pending Enter only while this draft and destination stay current.
use agstui_opencode_transport::{HomeTarget, READ_FAILED, SwitchboardTransport};
use opencode_tui::{Route, Tui, features::location};
use opentui::keymap::{Binding, Command, Condition, Disposer, Layer};
use std::{cell::RefCell, rc::Rc, sync::Arc};

struct Pending {
    text: String,
    target: Option<HomeTarget>,
}
type Hold = Rc<RefCell<Option<Rc<Pending>>>>;

fn enter(ui: &Tui, source: &Arc<SwitchboardTransport>, hold: &Hold) {
    if !matches!(&*ui.route(), Route::Home) || hold.borrow().is_some() {
        return;
    }
    let Some(text) = ui.textarea.borrow().as_ref().map(|area| area.text()) else {
        return;
    };
    if text.trim().is_empty() {
        return;
    }
    let pending = Rc::new(Pending {
        text,
        target: source.home_target(),
    });
    hold.replace(Some(pending.clone()));
    let mut at = location::active(ui);
    if let Some(folder) = source.start_folder() {
        at.directory = folder;
    }
    let reads = SwitchboardTransport::read_home_choices(&ui.data, &at);
    let window = ui.weak();
    let source = source.clone();
    let hold = hold.clone();
    ui.app.spawn(reads, move |_, complete| {
        if !hold
            .borrow()
            .as_ref()
            .is_some_and(|active| Rc::ptr_eq(active, &pending))
        {
            return;
        }
        hold.take();
        let Some(ui) = window.upgrade() else { return };
        if !matches!(&*ui.route(), Route::Home)
            || !source.home_is_current()
            || ui.dialogs.is_open()
            || !ui
                .textarea
                .borrow()
                .as_ref()
                .is_some_and(|area| area.text() == pending.text)
            || pending
                .target
                .as_ref()
                .is_some_and(|target| Some(target) != source.home_target().as_ref())
        {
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
            ui.keymap.dispatch("prompt.submit", None);
        } else {
            ui.toasts.error(READ_FAILED);
        }
    });
}

pub(super) fn install(
    tui: &Tui,
    transport: Arc<SwitchboardTransport>,
) -> (Disposer, Disposer, Disposer) {
    let hold = Hold::default();
    let window = tui.weak();
    let cancel = hold.clone();
    let leave = tui.keymap.keymap().on_state(move || {
        if window
            .upgrade()
            .is_none_or(|ui| !matches!(&*ui.route(), Route::Home))
        {
            cancel.take();
        }
    });
    let window = tui.weak();
    let start = transport.clone();
    let gate = Layer::new()
        .priority(4)
        .enabled(Condition::when(move || {
            window.upgrade().is_some_and(|ui| {
                matches!(&*ui.route(), Route::Home)
                    && !ui.dialogs.is_open()
                    && ui.keymap.mode() == "base"
                    && !start.needs_workspace()
                    && ui.textarea.borrow().as_ref().is_some_and(|area| {
                        ui.app.focused().is_some_and(|widget| widget.is(area))
                            && !area.text().trim().is_empty()
                            && area.text() != "/folder"
                    })
            })
        }))
        .binding(Binding::new("enter").cmd("switchboard.start.submit"));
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
        commands = commands.command(Command::new(command, move |_| {
            let Some(ui) = window.upgrade() else { return };
            if close {
                opencode_tui::tabs::close(&ui, None);
            }
            opencode_tui::features::clear::navigate_new(&ui);
            ui.dialogs.clear();
        }));
    }
    (
        leave,
        tui.keymap.keymap().register_layer(gate),
        tui.keymap.keymap().register_layer(commands),
    )
}
