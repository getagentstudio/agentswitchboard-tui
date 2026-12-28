//! Observe OpenCode's open roots; The picker and the status line read the same sample.
use agstui_opencode_transport::{SwitchboardTransport, TabStore};
use agstui_switchboard_plugin::PluginHandle;
use opencode_tui::Tui;
use opentui::keymap::Disposer;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};

pub(super) fn install(
    tui: &Rc<Tui>,
    source: Arc<SwitchboardTransport>,
    plugin: PluginHandle,
) -> Disposer {
    let runner = source.clone();
    tui.app.spawn(
        async move { runner.follow_tab_activity().await },
        |_, ()| {},
    );
    let ui = tui.weak();
    let painting = Cell::new(false);
    let store = RefCell::new(TabStore::default());
    let refresh = Rc::new(move || {
        let Some(ui) = ui.upgrade() else { return };
        if painting.replace(true) {
            return;
        }
        let ids = ui.tabs.open_ids(&ui);
        if source.watch_tabs(&ids, ui.tabs.current(&ui)) {
            plugin.state().refresh();
        }
        let marks = source.background_marks();
        let by_id = ids
            .into_iter()
            .filter_map(|id| {
                let actual = source.real_id(&id).unwrap_or_else(|| id.clone());
                marks
                    .iter()
                    .find(|(target, _)| target.session_id == actual)
                    .map(|(_, mark)| (id, *mark))
            })
            .collect();
        store.borrow_mut().paint(&ui.data, by_id);
        painting.set(false);
    });
    let answer = refresh.clone();
    tui.app
        .on_message(move |_, _: &crate::desktop_actions::Refresh| answer());
    refresh();
    tui.keymap.keymap().on_state(move || refresh())
}
