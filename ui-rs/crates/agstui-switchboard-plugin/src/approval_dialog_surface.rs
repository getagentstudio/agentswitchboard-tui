use crate::{
    ActiveSession, PluginAction, PluginHandle,
    dialog_layout::{Cursor, Grid, NAVIGATION, key_name, layer, register_dialog},
    question_fields::QuestionForm,
};
use agentstudio_gateway_contract::local_approval_wire::{
    GatewayApprovalAnswer, GatewayApprovalOption, GatewayOptionEffect as Effect,
    GatewayOptionLifetime as Lifetime, GatewayWaitingApproval as Offer,
};
use agstui_driving_core::{ApprovalListState, DecisionKey, PendingDecision};
use opencode_plugin_abi::{
    Setup,
    interact::{Event, Handled, LayerScope},
    v2::{Node, Place, Surface},
};
use std::{cell::RefCell, rc::Rc};

pub const NAME: &str = "switchboard.approvals";
const CHOICES: [(&str, &str); 3] = [("a", "Allow once"), ("w", "Allow always"), ("d", "Decline")];

fn option_id(options: &[GatewayApprovalOption], key: &str) -> Option<u8> {
    let short = |o: &GatewayApprovalOption| {
        matches!(
            o.lasts,
            Lifetime::ThisRequest | Lifetime::ThisTurn | Lifetime::ThisSession
        )
    };
    let refusal = if options
        .iter()
        .any(|o| o.effect == Effect::Decline && short(o))
    {
        Effect::Decline
    } else {
        Effect::Abort
    };
    let mut choices = options.iter().filter(|o| match key {
        "a" => o.effect == Effect::Allow && o.lasts == Lifetime::ThisRequest && !o.allow_always,
        "w" => o.effect == Effect::Allow && o.lasts == Lifetime::KeptUntilChanged && o.allow_always,
        "d" => o.effect == refusal && short(o),
        _ => false,
    });
    let id = choices.next()?.id;
    ((1..=16).contains(&id)
        && choices.next().is_none()
        && options.iter().filter(|o| o.id == id).count() == 1)
        .then_some(id)
}

fn retry_offered(offer: &Offer, pending: &PendingDecision) -> bool {
    if pending.in_flight {
        return false;
    }
    match (offer, &pending.answer) {
        (
            Offer::ProviderApproval { options, .. },
            GatewayApprovalAnswer::Approval { option_id: id },
        ) => CHOICES
            .iter()
            .any(|(key, _)| option_id(options, key) == Some(*id)),
        (Offer::ProviderQuestion { .. }, GatewayApprovalAnswer::Question { .. }) => true,
        _ => false,
    }
}

#[derive(Default)]
struct ApprovalDialog {
    scroll: Cursor,
    index: usize,
    shown: Option<(DecisionKey, Offer)>,
    form: QuestionForm,
    was_pending: bool,
    refusal: Option<String>,
}

fn pending_for<'a>(session: &'a ActiveSession, key: &DecisionKey) -> Option<&'a PendingDecision> {
    session.pending.iter().find(|p| p.key == *key)
}

impl ApprovalDialog {
    fn render(
        &mut self,
        active: Option<&ActiveSession>,
        state_handle: &crate::SwitchboardPluginState,
        grid: Grid<'_>,
    ) -> Node {
        let state = active
            .and_then(|s| s.approvals.as_ref())
            .map(|slot| &slot.state);
        let mut lines = Vec::new();
        let mut footer = Vec::new();
        let mut heading = "Approvals".to_owned();
        let mut current = None;
        match (active, state) {
            (Some(session), Some(ApprovalListState::Ready { items, .. })) if !items.is_empty() => {
                self.index = self.index.min(items.len() - 1);
                if let Some(item) = items.get(self.index) {
                    let key = DecisionKey {
                        target: session.target.clone(),
                        request_id: item.request_id().into(),
                    };
                    if self
                        .shown
                        .as_ref()
                        .is_none_or(|(old, offer)| old != &key || offer != item)
                    {
                        self.scroll = Cursor::default();
                        self.form = QuestionForm::default();
                        self.was_pending = false;
                        self.refusal = None;
                    }
                    let pending = pending_for(session, &key);
                    if pending.is_some() {
                        self.refusal = None;
                    } else if let Some(reason) = state_handle
                        .take_refusal(&key)
                        .or_else(|| self.was_pending.then(|| "Decision not saved".to_owned()))
                    {
                        self.form = QuestionForm::default();
                        self.scroll = Cursor::default();
                        self.refusal = Some(reason);
                    }
                    self.was_pending = pending.is_some();
                    if let Some(reason) = &self.refusal {
                        lines.extend(grid.wrap(reason));
                    }
                    let kind = match item {
                        Offer::ProviderApproval {
                            title,
                            description,
                            subject,
                            options,
                            ..
                        } => {
                            lines.extend(grid.wrap(title));
                            for value in subject.iter().chain(description) {
                                lines.extend(grid.wrap(value));
                            }
                            if pending.is_none() {
                                for (key, label) in CHOICES {
                                    if option_id(options, key).is_some() {
                                        footer.push(grid.row(
                                            format!("choice-{key}"),
                                            &format!("[{key}] {label}"),
                                            true,
                                        ));
                                    }
                                }
                                if footer.is_empty() {
                                    footer.push(grid.row(
                                        "unsupported",
                                        "No supported option",
                                        false,
                                    ));
                                }
                            }
                            "Approval"
                        }
                        Offer::ProviderQuestion { prompt, fields, .. } => {
                            lines.extend(grid.wrap(prompt));
                            self.form.render(
                                fields,
                                grid,
                                &mut lines,
                                &mut footer,
                                pending.is_none(),
                            );
                            "Question"
                        }
                    };
                    if let Some(pending) = pending {
                        let label = if pending.in_flight {
                            "Decision pending..."
                        } else if retry_offered(item, pending) {
                            "[r] Retry decision"
                        } else {
                            "Offer changed · refresh"
                        };
                        footer.push(grid.row("pending", label, true));
                        if let Some(cause) = &pending.last_error {
                            lines.extend(grid.wrap(cause));
                        }
                    }
                    heading = format!("{kind} {}/{}", self.index + 1, items.len());
                    if items.len() > 1 {
                        heading.push_str("  ← →");
                    }
                    current = Some((key, item.clone()));
                }
            }
            (_, Some(ApprovalListState::Unavailable { reason, .. })) => {
                lines.extend(grid.wrap("Approvals unavailable:"));
                lines.extend(grid.wrap(reason));
            }
            (_, Some(ApprovalListState::Ready { .. })) => lines.push("No waiting requests".into()),
            _ => lines.push("Loading approvals...".into()),
        }
        self.shown = current;
        footer.push(grid.row("close", "Esc close", false));
        let page = grid.rows.saturating_sub(1 + footer.len()).max(1);
        self.scroll.fit(page, lines.len().saturating_sub(page));
        let mut rows = vec![grid.row("heading", &heading, true)];
        rows.extend(
            lines
                .iter()
                .enumerate()
                .skip(self.scroll.position)
                .take(page)
                .map(|(index, line)| grid.row(format!("line-{index}"), line, false)),
        );
        rows.extend(footer);
        Node::column(rows).with_id(NAME)
    }

    fn action(&mut self, session: &ActiveSession, key: &str) -> Option<PluginAction> {
        let (seen, offer) = self.shown.as_ref()?;
        if seen.target != session.target {
            return None;
        }
        let slot = session.approvals.as_ref()?;
        let ApprovalListState::Ready { items, .. } = &slot.state else {
            return None;
        };
        if items.get(self.index) != Some(offer)
            || slot.terminally_decided.contains(&seen.request_id)
        {
            return None;
        }
        if let Some(pending) = pending_for(session, seen) {
            return (key == "r" && retry_offered(offer, pending))
                .then(|| PluginAction::RetryPendingDecision(pending.clone()));
        }
        let answer = match offer {
            Offer::ProviderApproval { options, .. } => GatewayApprovalAnswer::Approval {
                option_id: option_id(options, key)?,
            },
            Offer::ProviderQuestion { fields, .. } if key == "enter" => self.form.answer(fields)?,
            Offer::ProviderQuestion { .. } => return None,
        };
        self.refusal = None;
        Some(PluginAction::Decide {
            key: seen.clone(),
            answer,
        })
    }
}

pub fn register(setup: &mut Setup<'_>, handle: PluginHandle) {
    register_dialog(setup, NAME, "Review approvals and questions");
    let dialog = Rc::new(RefCell::new(ApprovalDialog::default()));
    let renderer = dialog.clone();
    let source = handle.clone();
    let keys = [
        NAVIGATION,
        &["a", "w", "d", "r", "left", "right", "enter", "tab"],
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
        .layers(vec![layer(LayerScope::Surface, &keys)])
        .on(move |host, event| {
            let mut dialog = dialog.borrow_mut();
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
                dialog.index = if key == "left" {
                    dialog.index.saturating_sub(1)
                } else {
                    dialog.index.saturating_add(1)
                };
                return Handled::Consume;
            }
            if let Some(active) = handle.state().snapshot().active
                && let Some(action) = dialog.action(&active, key)
            {
                drop(dialog);
                handle.state().send(action);
                return Handled::Consume;
            }
            Handled::Pass
        }),
    );
}

#[cfg(test)]
#[path = "scroll_layout_hegel_test.rs"]
mod scroll_layout_hegel;
#[cfg(test)]
#[path = "approval_dialog_surface_test.rs"]
mod tests;
