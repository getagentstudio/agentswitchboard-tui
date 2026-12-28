use agstui_opencode_transport::SwitchboardTransport;
use opencode_tui::{Route, Tui};
use std::sync::Arc;

pub(super) fn restore(tui: &Tui, question: &str) {
    if let Some(area) = tui.textarea.borrow().clone() {
        if area.text().is_empty() {
            area.set_text(question);
        } else if area.text() != question {
            area.set_text(format!("{}\n{question}", area.text()));
        }
    }
}
pub(super) fn send(
    tui: &Tui,
    transport: Arc<SwitchboardTransport>,
    child: String,
    question: String,
    loaded: bool,
) {
    if !matches!(&*tui.route(),Route::Session{id} if id.as_str()==child) {
        return;
    }
    if !loaded {
        restore(tui, &question);
        tui.toasts
            .error("The new chat couldn't be read. Your question hasn't been sent.");
        return;
    }
    let weak = tui.weak();
    let draft = question.clone();
    tui.app.spawn(
        async move { transport.send_fork_question(&child, &question).await },
        move |_, reply| {
            if let Some(tui) = weak.upgrade() {
                match reply {
                    Ok(Some(reason)) => tui
                        .toasts
                        .error(format!("Couldn't name the new chat. {reason}")),
                    Err(reason) => {
                        restore(&tui, &draft);
                        tui.toasts.error(reason);
                    }
                    Ok(None) => {}
                }
            }
        },
    );
}
