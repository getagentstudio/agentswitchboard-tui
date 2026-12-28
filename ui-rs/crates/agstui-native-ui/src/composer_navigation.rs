//! Automatic navigation is conditional on the editor the person left behind.
use agstui_opencode_transport::SwitchboardTransport;
use opencode_tui::{Route, Tui};
use std::{cell::RefCell, rc::Rc, sync::Arc};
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
) -> impl Fn(&Tui, String, String) + use<> {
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

    // A creation mounts its provisional composer before the Router names the chat.
    let initial = Rc::new(RefCell::new(None));
    let saved = initial.clone();
    let window = ui.weak();
    ui.app.on_layout_changed(move |_, _, _| {
        let Some(ui) = window.upgrade() else {
            return;
        };
        let route = ui.route();
        if let Route::Session { id } = &*route
            && (source.is_starting(id.as_str()) || ui.data.read(|s| s.is_creating(id)))
        {
            saved
                .borrow_mut()
                .get_or_insert_with(|| (route, empty_epoch(&ui)));
        } else {
            saved.take();
        }
    });
    move |ui, alias, real| {
        let route = ui.route();
        if !matches!(&*route,Route::Session{id} if id.as_str()==alias) {
            return;
        }
        let current = empty_epoch(ui);
        if current.is_some()
            && initial
                .take()
                .is_none_or(|(then, epoch)| Rc::ptr_eq(&then, &route) && epoch == current)
        {
            ui.navigate(Route::Session { id: real.into() });
        } else {
            opencode_tui::tabs::open(ui, &real);
            ui.toasts.error("Chat ready · F6");
        }
    }
}
