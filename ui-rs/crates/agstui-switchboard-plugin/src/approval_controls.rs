use super::{ApprovalListState, NAME, PluginAction, PluginHandle, open};
fn open_approvals(host: &dyn opencode_plugin_abi::Host, handle: &PluginHandle) {
    let state = handle.state();
    if let Some(active) = state.snapshot().active
        && !active.approvals_paused()
        && active
            .approvals
            .as_ref()
            .is_none_or(|slot| slot.fresh_items().is_none_or(<[_]>::is_empty))
        && state.interaction().checking_approvals.as_ref() != Some(&active.target)
    {
        state.interaction().checking_approvals = Some(active.target.clone());
        // An initial read can already have a generation without ever
        // having shown the person an answer.
        let seen = match active.approvals.map(|slot| slot.state) {
            Some(
                ApprovalListState::Ready { generation, .. }
                | ApprovalListState::Unavailable { generation, .. },
            ) => generation,
            Some(ApprovalListState::Unknown) | None => 0,
        };
        state.send(PluginAction::RefreshApprovals(active.target, seen));
    }
    open(host, NAME);
}

use super::{
    ApprovalDialog, Display, Event, Grid, Handled, LayerScope, NAVIGATION, Offer, Place, Rc,
    RefCell, Setup, Surface, key_name, layer,
};
pub fn register(setup: &mut Setup<'_>, handle: PluginHandle) {
    let opener = handle.clone();
    setup.command(
        opencode_plugin_abi::Command::new(NAME)
            .title("Review approvals and questions")
            .palette()
            .slash("requests"),
        move |host, _| {
            if let Some(message) = opener.state().snapshot().send_block {
                host.toast(opencode_plugin_abi::Toast::new(
                    opencode_plugin_abi::Variant::Info,
                    message,
                ));
            } else {
                open_approvals(host, &opener);
            }
        },
    );
    let dialog = Rc::new(RefCell::new(ApprovalDialog::default()));
    let renderer = dialog.clone();
    let monitor = dialog.clone();
    let observer = handle.clone();
    setup.on_wake(move |host| {
        let Some(active) = observer.state().snapshot().active else {
            return;
        };
        let close = match &*monitor.borrow() {
            ApprovalDialog {
                display: Display::Showing { key, request, .. },
                ..
            } => {
                request.refusal().is_none()
                    && key.target == active.target
                    && !observer.state().has_refusal(key)
                    && !active.approvals_paused()
                    && active
                        .approvals
                        .as_ref()
                        .and_then(|slot| slot.fresh_items())
                        .is_some_and(<[_]>::is_empty)
            }
            _ => false,
        };
        if close {
            monitor.borrow_mut().leave();
            crate::dialog_layout::close(host, NAME);
        }
    });
    let source = handle.clone();
    let keys = [NAVIGATION, &["left", "right", "enter", "tab"]].concat();
    setup.surface(
        Surface::new(NAME, Place::Dialog(NAME.into()), move |view| {
            renderer.borrow_mut().render(
                source.state().snapshot().active.as_ref(),
                source.state(),
                Grid::dialog(view),
            )
        })
        .layers(vec![{
            let mut bindings = layer(LayerScope::Surface, &keys);
            bindings.any = true;
            bindings.paste = true;
            bindings
        }])
        .on(move |host, event| route_input(host, event, &dialog, &handle, &keys)),
    );
}

fn route_input(
    host: &dyn opencode_plugin_abi::Host,
    event: &Event,
    dialog: &RefCell<ApprovalDialog>,
    handle: &PluginHandle,
    keys: &[&str],
) -> Handled {
    let mut dialog = dialog.borrow_mut();
    let active = handle.state().snapshot().active;
    if matches!(event, Event::Closed { .. }) {
        dialog.leave();
        return Handled::Pass;
    }
    let bound = matches!(event, Event::Change { .. } | Event::Submit { .. })
        || key_name(event).is_some_and(|k| keys.contains(&k) || k.len() == 1 || k == "space");
    let fallback = if bound {
        Handled::Consume
    } else {
        Handled::Pass
    };
    let Display::Showing {
        key: seen, request, ..
    } = &dialog.display
    else {
        let Some(text) = crate::approval_visibility::printable(event) else {
            return fallback;
        };
        drop(dialog);
        crate::dialog_layout::close(host, NAME);
        host.edit_composer(opencode_plugin_abi::ComposerEdit::Insert { text });
        return Handled::Consume;
    };
    let question = matches!(&request.offer, Offer::ProviderQuestion { .. })
        && !active
            .as_ref()
            .is_some_and(|session| super::pending_for(session, seen).is_some());
    let reviewing = question && request.form.reviewing();
    if (!question || reviewing)
        && let Some(text) = crate::approval_visibility::printable(event)
    {
        dialog.selected = None;
        drop(dialog);
        crate::dialog_layout::close(host, NAME);
        host.edit_composer(opencode_plugin_abi::ComposerEdit::Insert { text });
        return Handled::Consume;
    }
    let fresh = active
        .as_ref()
        .and_then(|s| s.approvals.as_ref())
        .and_then(|slot| slot.fresh_items());
    if request.refusal().is_some()
        && key_name(event).is_some()
        && fresh.is_some_and(|items| {
            !items
                .iter()
                .any(|item| item.request_id() == seen.request_id)
        })
    {
        dialog.leave();
        drop(dialog);
        handle.state().refresh();
        return Handled::Consume;
    }
    let next = Some(super::Decision::Next);
    let request_next = crate::dialog_layout::tapped(event) == Some("next-request")
        || (dialog.selected == next && key_name(event) == Some("enter"));
    if request_next && dialog.visible.contains(&super::Decision::Next) {
        if let Display::Showing { count, .. } = dialog.display
            && count > 1
        {
            dialog.move_to = Some((dialog.index + 1) % count);
            dialog.selected = None;
            handle.state().refresh();
        }
        return Handled::Consume;
    }
    let choosing = question
        && matches!(&dialog.display, Display::Showing{request,..} if matches!(&request.offer,Offer::ProviderQuestion{fields,..} if request.form.choosing(fields)));
    if choosing
        && let Display::Showing { request, .. } = &mut dialog.display
        && let Offer::ProviderQuestion { fields, .. } = &request.offer
        && request.form.choose(fields, event)
    {
        dialog.selected = None;
        handle.state().refresh();
        return Handled::Consume;
    }
    if (!question || matches!(event, Event::Pointer(_))) && dialog.select(event) {
        handle.state().refresh();
        return Handled::Consume;
    }
    let Display::Showing { request, .. } = &mut dialog.display else {
        return fallback;
    };
    let mut key = match event {
        Event::Change { node, text, .. } if question && request.form.edit(node, text) => {
            return Handled::Consume;
        }
        Event::Submit { node, text, .. } if question && request.form.edit(node, text) => "enter",
        Event::Paste { .. } if question => "",
        _ => match key_name(event) {
            Some(key) => key,
            None => return fallback,
        },
    };

    if question && matches!(event, Event::Key(_) | Event::Paste { .. }) {
        let focused = host.focused().node.as_deref() == Some("answer");
        if !reviewing && !choosing && matches!(key, "left" | "right") {
            return Handled::Pass;
        }
        // Up still returns to the top of the question without changing fields.
        if !reviewing && !choosing && key == "up" {
            key = "home";
        }
        if key == "shift+tab" || ((choosing || reviewing) && matches!(key, "up" | "left")) {
            if let Offer::ProviderQuestion { fields, .. } = &request.offer {
                request.form.back(fields);
            }
            dialog.scroll = Default::default();
            host.focus("answer");
            handle.state().refresh();
            return Handled::Consume;
        }
        if matches!(key, "tab" | "right") {
            if reviewing
                || matches!(&request.offer, Offer::ProviderQuestion{fields,..} if crate::question_fields::QuestionForm::single(fields))
            {
                return Handled::Consume;
            }
            key = "enter";
        } else if !matches!(key, "up" | "down" | "pageup" | "pagedown" | "home" | "end") {
            if focused && !reviewing && !choosing {
                return Handled::Pass;
            }
            if let Some(text) = crate::approval_visibility::printable(event) {
                request.form.append(&text);
                host.focus("answer");
                return Handled::Consume;
            }
        }
    }
    if dialog.scroll.navigate(key) {
        return Handled::Consume;
    }
    if let Some(active) = active
        && let Some(action) = dialog.action(&active, handle.state(), key)
    {
        drop(dialog);
        handle.state().send(action);
        return Handled::Consume;
    }
    if key == "enter" {
        handle.state().refresh();
    }
    if question
        && key == "enter"
        && matches!(&dialog.display, Display::Showing{request,..} if !request.form.reviewing())
    {
        host.focus("answer");
        return Handled::Consume;
    }
    fallback
}
