//! The Router accepts only a full fork. Keep the host's palette command,
//! dialog kit and generated client without offering unsupported cut points.
use adapter_api::generated::SessionForkInput;
use opencode_tui::{Route, Tui};
use opencode_tui_ui::{
    confirm::{ConfirmProps, confirm},
    dialog::{DIALOG_LIST_INSET, DialogOptions, DialogSize, HeaderProps, header, layout_with},
    motion::Spinner,
};

const PENDING: &str = "switchboard.fork.pending";

pub(super) fn show(ui: &Tui) {
    let route = ui.route();
    let Route::Session { .. } = &*route else {
        return;
    };
    let weak = ui.weak();
    let props = ConfirmProps {
        title: "Fork session".into(),
        message: "Create a new session with a copy of this conversation? (Forking from an earlier message is not available yet.)".into(),
        confirm_label: Some("Fork".into()),
        cancel_label: Some("Cancel".into()),
        on_confirm: Some(std::rc::Rc::new(move || {
            let Some(ui) = weak.upgrade() else { return };
            let owner = weak.clone();
            let origin = route.clone();
            // Native confirm clears the dialog stack after this callback returns.
            ui.app.defer(move |_| {
                if let Some(ui) = owner.upgrade().filter(|ui| super::at_place(ui, &origin))
                    && let Route::Session { id } = &*origin
                {
                    fork_session(&ui, SessionForkInput { session_id: id.clone(), before: None });
                }
            });
        })),
        ..Default::default()
    };
    ui.dialogs.replace(
        move |cx| confirm(cx, props.clone()),
        None,
        DialogOptions::new(DialogSize::Medium),
    );
}

fn fork_session(ui: &Tui, input: SessionForkInput) {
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
    let parent = input.session_id.clone();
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
                    if pending && matches!(&*ui.route(), Route::Session { id } if *id == parent) {
                        ui.show_session(child);
                    } else {
                        opencode_tui::tabs::open(&ui, child.as_str());
                    }
                    crate::toast_notices::show_success(&ui, "Forked session");
                }
                Err(error) => crate::toast_notices::show_error(
                    &ui,
                    agstui_opencode_transport::request_reason(&error.to_string()),
                ),
            }
        },
    );
}
