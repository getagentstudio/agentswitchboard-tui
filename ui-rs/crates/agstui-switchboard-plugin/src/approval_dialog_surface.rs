use crate::tool_request_lines::{category, document};
use crate::{
    ActiveSession, PluginAction, PluginHandle,
    dialog_layout::{Cursor, Grid, NAVIGATION, key_name, layer, open},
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

/// Declining is always possible; allowing needs the whole request to have been on the screen.
fn waits_for_the_end(key: &str) -> bool {
    matches!(key, "a" | "w")
}

/// Sending an earlier Allow again allows the request as it stands now, so it waits like Allow does.
fn retry_waits_for_the_end(offer: &Offer, answer: &GatewayApprovalAnswer) -> bool {
    match (offer, answer) {
        (
            Offer::ProviderApproval { options, .. } | Offer::ProviderToolRequest { options, .. },
            GatewayApprovalAnswer::Approval { option_id },
        ) => options
            .iter()
            .any(|option| option.id == *option_id && option.effect == Effect::Allow),
        _ => false,
    }
}

fn choice_row(grid: Grid<'_>, id: String, choice: &str, enabled: bool) -> Node {
    if enabled {
        return grid.row(id, choice, true);
    }
    let full = format!("{choice} · read to the end first");
    let text = if full.chars().count() <= grid.width {
        full
    } else {
        format!("{choice} · ↓ first")
    };
    grid.row(id, &text, false)
}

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
    (id != 0 && choices.next().is_none() && options.iter().filter(|o| o.id == id).count() == 1)
        .then_some(id)
}

fn retry_offered(offer: &Offer, pending: &PendingDecision) -> bool {
    if pending.in_flight {
        return false;
    }
    match (offer, &pending.answer) {
        (
            Offer::ProviderApproval { options, .. } | Offer::ProviderToolRequest { options, .. },
            GatewayApprovalAnswer::Approval { option_id: id },
        ) => CHOICES
            .iter()
            .any(|(key, _)| option_id(options, key) == Some(*id)),
        (Offer::ProviderQuestion { .. }, GatewayApprovalAnswer::Question { .. }) => true,
        _ => false,
    }
}

struct Choice {
    id: String,
    label: String,
    /// It works only once the whole request has been on the screen.
    waits: bool,
}

#[derive(Default)]
struct ApprovalDialog {
    presented: Option<DecisionKey>,
    scroll: Cursor,
    /// The last row of `shown` has been on the screen.
    read_to_end: bool,
    index: usize,
    wrapped: Vec<String>,
    wrapped_width: usize,
    shown: Option<(DecisionKey, Offer)>,
    form: QuestionForm,
    was_pending: bool,
    refusal: Option<String>,
}

use super::approval_visibility::{approval_input_paused, pending_for};

impl ApprovalDialog {
    fn render(
        &mut self,
        active: Option<&ActiveSession>,
        state_handle: &crate::SwitchboardPluginState,
        grid: Grid<'_>,
    ) -> Node {
        let slot = active.and_then(|s| s.approvals.as_ref());
        let paused = active.is_some_and(|s| approval_input_paused(s, state_handle));
        if active.is_some_and(|s| s.approvals_slow) {
            return Node::column(grid.wrap("The requests can't be read now. Trying again. The list has taken more than 10 seconds.").iter().enumerate().map(|(i,line)|grid.row(format!("late-{i}"),line,true)).collect()).with_id(NAME);
        }
        let refreshing = slot.is_some_and(|s| s.is_refreshing());
        let state = slot.map(|s| &s.state);
        // A list change must not put another request under an armed key.
        // Keep the document at its current offset while its offer is stale.
        if !paused
            && let (Some((key, _)), Some(session), Some(slot)) = (&self.shown, active, slot)
            && key.target == session.target
            && !matches!(slot.state, ApprovalListState::Unknown)
            && !slot.terminally_decided.contains(&key.request_id)
        {
            let items = slot.fresh_items();
            if let Some(index) = items.and_then(|items| {
                items
                    .iter()
                    .position(|item| item.request_id() == key.request_id)
            }) {
                self.index = index;
            } else {
                let status = if refreshing {
                    "Refreshing approvals..."
                } else if matches!(slot.state, ApprovalListState::Unavailable { .. }) {
                    "Approvals unavailable:"
                } else if items.is_some_and(<[_]>::is_empty) {
                    "No waiting requests"
                } else {
                    "Offer changed · refresh"
                };
                let mut rows = vec![grid.row("heading", status, true)];
                if let ApprovalListState::Unavailable { reason, .. } = &slot.state {
                    if refreshing {
                        rows.push(grid.row("unavailable", "Approvals unavailable:", true));
                    }
                    for (index, line) in grid.wrap_literal(reason).iter().enumerate() {
                        rows.push(grid.row(format!("reason-{index}"), line, false));
                    }
                }
                let remaining = grid.rows.saturating_sub(rows.len() + 1);
                for (index, line) in self
                    .wrapped
                    .iter()
                    .enumerate()
                    .skip(self.scroll.position)
                    .take(remaining)
                {
                    rows.push(grid.row(format!("line-{index}"), line, false));
                }
                rows.push(grid.row("close", "Esc close", false));
                return Node::column(rows).with_id(NAME);
            }
        }
        let mut lines = Vec::new();
        let mut choices = Vec::new();
        let mut footer = Vec::new();
        let mut heading = "Approvals".to_owned();
        let mut divided = false;
        let mut suffix = Vec::new();
        match (active, slot.and_then(|s| s.fresh_items())) {
            _ if paused || refreshing => {
                if paused {
                    lines.extend(grid.wrap(
                        "Approvals paused — transcript stale or disconnected. Reconnect to review.",
                    ));
                }
                if refreshing {
                    lines.extend(grid.wrap("Refreshing approvals..."));
                    if let Some(ApprovalListState::Unavailable { reason, .. }) = state {
                        lines.extend(grid.wrap("Approvals unavailable:"));
                        lines.extend(grid.wrap_literal(reason));
                    }
                }
            }
            (Some(session), _)
                if state_handle.interaction().checking_approvals.as_ref()
                    == Some(&session.target) =>
            {
                lines.push("Loading approvals...".into())
            }
            (Some(session), Some(items)) if !items.is_empty() => {
                self.index = self.index.min(items.len() - 1);
                if let Some(item) = items.get(self.index) {
                    let key = DecisionKey {
                        target: session.target.clone(),
                        request_id: item.request_id().into(),
                    };
                    let changed = self
                        .shown
                        .as_ref()
                        .is_none_or(|(old, offer)| old != &key || offer != item);
                    if changed {
                        self.presented = Some(key.clone());
                        self.shown = Some((key.clone(), item.clone()));
                        self.scroll = Cursor::default();
                        self.read_to_end = false;
                        self.form = QuestionForm::default();
                        self.was_pending = false;
                        self.refusal = None;
                    }
                    divided = true;
                    if changed || self.wrapped_width != grid.width {
                        self.wrapped = document(grid, item);
                        self.wrapped_width = grid.width;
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
                        self.read_to_end = false;
                        self.refusal = Some(reason);
                    }
                    self.was_pending = pending.is_some();
                    if let Some(reason) = &self.refusal {
                        lines.extend(grid.wrap_literal(reason));
                    }
                    let kind = match item {
                        Offer::ProviderApproval { options, .. }
                        | Offer::ProviderToolRequest { options, .. } => {
                            if pending.is_none() {
                                choices.extend(
                                    CHOICES
                                        .into_iter()
                                        .filter(|(key, _)| option_id(options, key).is_some())
                                        .map(|(key, label)| Choice {
                                            id: format!("choice-{key}"),
                                            label: format!("[{key}] {label}"),
                                            waits: waits_for_the_end(key),
                                        }),
                                );
                                if choices.is_empty() {
                                    footer.push(grid.row(
                                        "unsupported",
                                        "No supported option",
                                        false,
                                    ));
                                }
                            }
                            "Approval"
                        }
                        Offer::NotShown { .. } => "Approval",
                        Offer::ProviderQuestion { fields, .. } => {
                            self.form.render(
                                fields,
                                grid,
                                &mut suffix,
                                &mut footer,
                                pending.is_none(),
                            );
                            "Question"
                        }
                    };
                    if let Some(pending) =
                        pending.filter(|_| !matches!(item, Offer::NotShown { .. }))
                    {
                        if pending.in_flight {
                            footer.push(grid.row("pending", "Decision pending...", true));
                        } else if retry_offered(item, pending) {
                            choices.push(Choice {
                                id: "pending".into(),
                                label: "[r] Retry decision".into(),
                                waits: retry_waits_for_the_end(item, &pending.answer),
                            });
                        } else {
                            footer.push(grid.row("pending", "Offer changed · refresh", true));
                        }
                        if let Some(cause) = &pending.last_error {
                            suffix.extend(grid.wrap_literal(cause));
                        }
                    }
                    heading = format!("{kind} {}/{}", self.index + 1, items.len());
                    if let Offer::ProviderToolRequest { tool_kind, .. } = item {
                        heading.push_str(category(*tool_kind));
                    }
                    if items.len() > 1 {
                        heading.push_str("  ← →");
                    }
                }
            }
            (_, Some(_)) => lines.push("No waiting requests".into()),
            _ => {
                if let Some(ApprovalListState::Unavailable { reason, .. }) = state {
                    lines.extend(grid.wrap("Approvals unavailable:"));
                    lines.extend(grid.wrap_literal(reason));
                } else {
                    lines.push("Loading approvals...".into());
                }
            }
        }
        if !divided && !paused && !refreshing {
            self.shown = None;
            self.wrapped = Vec::new();
        }
        let body = if divided {
            self.wrapped.as_slice()
        } else {
            &[]
        };
        let count = lines.len() + body.len() + suffix.len();
        footer.push(grid.row("close", "Esc close", false));
        let controls = usize::from(divided) + choices.len() + footer.len();
        let page = grid.rows.saturating_sub(1 + controls).max(1);
        let offset = if paused || refreshing {
            0
        } else {
            self.scroll.fit(page, count.saturating_sub(page));
            self.read_to_end |= divided && self.scroll.position == self.scroll.last;
            self.scroll.position
        };
        let mut rows = vec![grid.row("heading", &heading, true)];
        // Index only the visible rows. Deep scrolling must not walk all previous pages.
        for index in offset..count.min(offset + page) {
            let line = if index < lines.len() {
                lines.get(index)
            } else if index < lines.len() + body.len() {
                body.get(index - lines.len())
            } else {
                suffix.get(index - lines.len() - body.len())
            };
            if let Some(line) = line {
                rows.push(grid.row(format!("line-{index}"), line, false));
            }
        }
        if divided {
            let below = count.saturating_sub(offset + page);
            rows.push(grid.row("divider", &grid.divider(below), false));
        }
        rows.extend(choices.into_iter().map(|Choice { id, label, waits }| {
            choice_row(grid, id, &label, self.read_to_end || !waits)
        }));
        rows.extend(footer);
        Node::column(rows).with_id(NAME)
    }

    fn action(
        &mut self,
        session: &ActiveSession,
        state_handle: &crate::SwitchboardPluginState,
        key: &str,
    ) -> Option<PluginAction> {
        if approval_input_paused(session, state_handle) {
            return None;
        }
        let (seen, offer) = self.shown.as_ref()?;
        if seen.target != session.target {
            return None;
        }
        let slot = session.approvals.as_ref()?;
        let items = slot.fresh_items()?;
        if items.get(self.index) != Some(offer)
            || slot.terminally_decided.contains(&seen.request_id)
        {
            return None;
        }
        if let Some(pending) = pending_for(session, seen) {
            let read = self.read_to_end || !retry_waits_for_the_end(offer, &pending.answer);
            return (key == "r" && read && retry_offered(offer, pending))
                .then(|| PluginAction::RetryPendingDecision(pending.clone()));
        }
        let answer = match offer {
            Offer::ProviderApproval { .. } | Offer::ProviderToolRequest { .. }
                if waits_for_the_end(key) && !self.read_to_end =>
            {
                return None;
            }
            Offer::ProviderApproval { options, .. }
            | Offer::ProviderToolRequest { options, .. } => GatewayApprovalAnswer::Approval {
                option_id: option_id(options, key)?,
            },
            Offer::ProviderQuestion { fields, .. } if key == "enter" => self.form.answer(fields)?,
            Offer::ProviderQuestion { .. } | Offer::NotShown { .. } => return None,
        };
        self.refusal = None;
        Some(PluginAction::Decide {
            key: seen.clone(),
            answer,
        })
    }
}

pub(super) fn open_approvals(host: &dyn opencode_plugin_abi::Host, handle: &PluginHandle) {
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
        let close =
            monitor.borrow().presented.as_ref().is_some_and(|key| {
                key.target == active.target && pending_for(&active, key).is_none()
            }) && !approval_input_paused(&active, observer.state())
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
            "a", "w", "d", "r", "left", "right", "enter", "tab", "space", "1", "2", "3", "4", "5",
            "6", "7", "8", "9",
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
            if active
                .as_ref()
                .and_then(|s| s.approvals.as_ref())
                .and_then(|s| s.fresh_items())
                .is_some_and(<[_]>::is_empty)
                && let Some(text) = match event {
                    Event::Key(k) => k
                        .text
                        .clone()
                        .filter(|t| !t.is_empty() && !t.chars().any(char::is_control)),
                    Event::Paste { text, .. } => Some(text.clone()),
                    _ => None,
                }
            {
                drop(dialog);
                crate::dialog_layout::close(host, NAME);
                host.edit_composer(opencode_plugin_abi::ComposerEdit::Insert { text });
                return Handled::Consume;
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

#[cfg(test)]
#[path = "scroll_layout_hegel_test.rs"]
mod scroll_layout_hegel;
#[cfg(test)]
#[path = "approval_dialog_surface_test.rs"]
mod tests;
#[cfg(test)]
#[path = "tool_request_lines_test.rs"]
mod tool_tests;
