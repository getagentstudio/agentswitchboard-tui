//! A fork may open another tab. A confirmed Home start replaces its own tab.
use agstui_opencode_transport::SwitchboardTransport;
use opencode_tui::{Route, Tui};
use std::{cell::RefCell, sync::Arc};
use tokio::sync::oneshot;

pub(super) fn edit_epoch(ui: &Tui) -> Option<u64> {
    ui.textarea
        .borrow()
        .as_ref()?
        .buffer()
        .info()
        .ok()
        .map(|info| info.content_epoch)
}
fn empty_epoch(ui: &Tui) -> Option<u64> {
    let area = ui.textarea.borrow();
    let info = area.as_ref()?.buffer().info().ok()?;
    (info.byte_count == 0).then_some(info.content_epoch)
}
struct ForkEditor {
    parent: String,
    destination: Option<(String, Option<u64>)>,
    answer: RefCell<Option<oneshot::Sender<Option<u64>>>>,
}

pub(super) fn install(
    ui: &Tui,
    source: Arc<SwitchboardTransport>,
) -> impl Fn(&Tui, String, String) -> Option<String> + use<> {
    let proxy = ui.app.proxy();
    source.set_fork_editor(Arc::new(move |parent, destination| {
        let (answer, read) = oneshot::channel();
        let _ = proxy.send(ForkEditor {
            parent,
            destination,
            answer: RefCell::new(Some(answer)),
        });
        read
    }));
    let window = ui.weak();
    ui.app.on_message(move |_, request: &ForkEditor| {
        let Some(reply) = request.answer.borrow_mut().take() else {
            return;
        };
        let Some(ui) = window.upgrade() else {
            return;
        };
        let current = matches!(&*ui.route(),Route::Session{id} if id.as_str()==request.parent);
        let epoch = current.then(|| empty_epoch(&ui)).flatten();
        if let Some((child, before)) = &request.destination
            && (epoch.is_none() || *before != epoch || !ui.dialogs.is_open())
        {
            opencode_tui::tabs::open(&ui, child);
            let _ = reply.send(None);
            return;
        }
        let _ = reply.send(epoch);
    });

    move |ui, alias, real| {
        let tabs = ui.tabs.open_ids(ui);
        let position = tabs.iter().position(|id| id == &alias)?;
        if source.real_id(&alias).as_ref() != Some(&real) || alias == real {
            return None;
        }
        let shown = matches!(&*ui.route(),Route::Session{id} if id.as_str()==alias);
        let target = real.as_str().into();
        if shown {
            // Dropping the old prompt saves its rich draft. The route watcher
            // transfers it before the new editor looks up its initial value.
            ui.show_session(target);
        } else {
            if let Some(draft) = ui.prompt.drafts.take(Some(&alias.as_str().into())) {
                ui.prompt.drafts.save(Some(&target), draft);
            }
            opencode_tui::tabs::open(ui, &real);
            source.complete_navigation(&real);
        }
        // Replace the slot in this callback, before the later deletion event.
        opencode_tui::tabs::close(ui, Some(&alias));
        opencode_tui::tabs::reorder(ui, &real, position);
        // Creation focused the new chat to send its first prompt. Restore
        // the watch of the selected tab without navigating away from it.
        if !shown
            && let Route::Session { id } = &*ui.route()
            && id.as_str() != real
            && source.focused_info(&real).is_some()
        {
            return Some(id.to_string());
        }
        None
    }
}
