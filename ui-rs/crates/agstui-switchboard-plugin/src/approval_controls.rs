use super::{ApprovalListState, NAME, PluginAction, PluginHandle, approval_input_paused, open};
pub(crate) fn open_approvals(host: &dyn opencode_plugin_abi::Host, handle: &PluginHandle) {
    let state = handle.state();
    if let Some(active) = state.snapshot().active
        && !approval_input_paused(&active, state)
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
    ApprovalDialog, Event, Grid, Handled, LayerScope, NAVIGATION, Offer, Place, Rc, RefCell, Setup,
    Surface, key_name, layer, pending_for,
};
pub fn register(setup: &mut Setup<'_>, handle: PluginHandle) {
    let opener = handle.clone();
    setup.command(
        opencode_plugin_abi::Command::new(NAME)
            .title("Review approvals and questions")
            .palette(),
        move |host, _| open_approvals(host, &opener),
    );
    let dialog = Rc::new(RefCell::new(ApprovalDialog::default()));
    let renderer = dialog.clone();
    let monitor = dialog.clone();
    let observer = handle.clone();
    setup.on_wake(move |host| {
        let Some(active) = observer.state().snapshot().active else {
            return;
        };
        let close = monitor.borrow().refusal.is_none()
            && monitor.borrow().presented.as_ref().is_some_and(|key| {
                !observer.state().has_refusal(key)
                    && key.target == active.target
                    && pending_for(&active, key).is_none()
            })
            && !approval_input_paused(&active, observer.state())
            && active
                .approvals
                .as_ref()
                .and_then(|slot| slot.fresh_items())
                .is_some_and(<[_]>::is_empty);
        if close {
            crate::dialog_layout::close(host, NAME);
        }
    });
    let source = handle.clone();
    let keys = [
        NAVIGATION,
        &[
            "f7", "a", "w", "d", "r", "left", "right", "enter", "tab", "space", "1", "2", "3", "4",
            "5", "6", "7", "8", "9",
        ],
    ]
    .concat();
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
        .on(move |host, event| {
            let mut dialog = dialog.borrow_mut();
            let active = handle.state().snapshot().active;
            let typing = active.as_ref().is_some_and(|s| {
                s.approvals_slow
                    || handle.state().interaction().checking_approvals.as_ref() == Some(&s.target)
                    || s.approvals
                        .as_ref()
                        .and_then(|a| a.fresh_items())
                        .is_none_or(<[_]>::is_empty)
            });
            if (typing || dialog.gate.needs_review)
                && dialog.refusal.is_none()
                && let Some(text) = crate::approval_visibility::printable(event)
            {
                drop(dialog);
                crate::dialog_layout::close(host, NAME);
                host.edit_composer(opencode_plugin_abi::ComposerEdit::Insert { text });
                return Handled::Consume;
            }
            if !matches!(event, Event::Closed { .. })
                && active.as_ref().is_none_or(|session| {
                    approval_input_paused(session, handle.state())
                        || handle.state().interaction().checking_approvals.as_ref()
                            == Some(&session.target)
                        || session.approvals.as_ref().is_some_and(|slot| {
                            slot.is_refreshing()
                                || matches!(slot.state, ApprovalListState::Unavailable { .. })
                        })
                })
            {
                return if matches!(event, Event::Change { .. } | Event::Submit { .. })
                    || key_name(event).is_some_and(|key| keys.contains(&key))
                {
                    Handled::Consume
                } else {
                    Handled::Pass
                };
            }
            let key = match event {
                Event::Closed { .. } => {
                    *dialog = ApprovalDialog::default();
                    return Handled::Pass;
                }
                Event::Change { node, text, .. } if dialog.form.edit(node, text) => {
                    return Handled::Consume;
                }
                Event::Submit { node, text, .. } if dialog.form.edit(node, text) => "enter",
                _ => match key_name(event) {
                    Some(key) => key,
                    None => return Handled::Pass,
                },
            };
            if matches!(
                key,
                "f7" | "tab"
                    | "up"
                    | "down"
                    | "left"
                    | "right"
                    | "home"
                    | "end"
                    | "pageup"
                    | "pagedown"
            ) && dialog.shown.is_some()
            {
                dialog.gate.needs_review = false;
                if key == "f7" {
                    return Handled::Consume;
                }
            }
            let question = matches!(dialog.shown, Some((_, Offer::ProviderQuestion { .. })));
            if question && key == "tab" {
                if host.focused().node.as_deref() == Some("answer") {
                    host.blur();
                } else {
                    host.focus("answer");
                }
                return Handled::Consume;
            }
            if question
                && matches!(event, Event::Key(_))
                && host.focused().node.as_deref() == Some("answer")
                && matches!(
                    key,
                    "enter" | "a" | "w" | "d" | "r" | "j" | "k" | "home" | "end" | "left" | "right"
                )
            {
                return Handled::Pass;
            }
            if dialog.scroll.navigate(key) {
                return Handled::Consume;
            }
            if key == "left" || key == "right" {
                dialog.shown = None;
                dialog.index = if key == "left" {
                    dialog.index.saturating_sub(1)
                } else {
                    dialog.index.saturating_add(1)
                };
                return Handled::Consume;
            }
            if let Some(active) = active
                && let Some(action) = dialog.action(&active, handle.state(), key)
            {
                drop(dialog);
                handle.state().send(action);
                return Handled::Consume;
            }
            Handled::Pass
        }),
    );
}
