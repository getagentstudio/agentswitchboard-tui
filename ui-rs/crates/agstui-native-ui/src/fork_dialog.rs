//! The Router accepts only a full fork. Keep the host's palette command,
//! dialog kit and generated client without offering unsupported cut points.
use adapter_api::generated::SessionForkInput;
use opencode_tui::{Route, Tui};
use opencode_tui_ui::{
    dialog::{DIALOG_LIST_INSET, DialogOptions, DialogSize, HeaderProps, header, layout_with},
    motion::Spinner,
    select::{self, SelectOption, SelectProps},
};

const PENDING: &str = "switchboard.fork.pending";

pub(super) fn show(ui: &Tui) {
    let route = ui.route();
    let Route::Session { id } = &*route else {
        return;
    };
    let id = id.clone();
    let weak = ui.weak();
    let whole = SelectOption::new("Full session", ())
        .description("Forking at a message is unavailable")
        .on_select(move |_| {
            let Some(ui) = weak
                .upgrade()
                .filter(|ui| std::rc::Rc::ptr_eq(&ui.route(), &route))
            else {
                return;
            };
            let input = SessionForkInput {
                session_id: id.clone(),
                before: None,
            };
            ui.dialogs.replace(
                |cx| {
                    let spinner = Spinner::new(&cx.app)
                        .color(cx.theme.text.muted)
                        .label("Forking session…");
                    layout_with(
                        cx,
                        &header(cx, HeaderProps::new("Fork session")),
                        &spinner,
                        None,
                        DIALOG_LIST_INSET,
                        1,
                    )
                },
                None,
                DialogOptions::new(DialogSize::Large).key(PENDING),
            );
            let parent = id.clone();
            let owner = ui.weak();
            let client = ui.data.client().clone();
            ui.app.spawn(
                async move { client.session_fork(&input).await },
                move |_, result| {
                    let Some(ui) = owner.upgrade() else { return };
                    let pending = ui.dialogs.key().as_deref() == Some(PENDING);
                    if pending {
                        ui.dialogs.clear();
                    }
                    match result {
                        Ok(info) => {
                            let child = info.id.clone();
                            ui.data.remember(info);
                            if pending && matches!(&*ui.route(),Route::Session{id} if *id==parent) {
                                ui.show_session(child);
                            } else {
                                opencode_tui::tabs::open(&ui, child.as_str());
                            }
                            ui.toasts.show(opencode_tui_ui::toast::ToastOptions::new(
                                opencode_tui_ui::toast::Variant::Success,
                                "Forked session",
                            ));
                        }
                        Err(error) => ui.toasts.error(error.to_string()),
                    }
                },
            );
        });
    ui.dialogs.replace(
        move |cx| select::select(cx, SelectProps::new("Fork session", vec![whole.clone()])).0,
        None,
        DialogOptions::new(DialogSize::Large),
    );
}
