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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decision {
    Once,
    Always,
    Decline,
    Retry,
    Next,
}

use Decision::{Always, Decline, Once, Retry};

const CHOICES: [(Decision, &str); 3] = [
    (Once, "Allow once"),
    (Always, "Allow always"),
    (Decline, "Decline"),
];

impl Decision {
    fn node(self) -> &'static str {
        match self {
            Once => "choice-once",
            Always => "choice-always",
            Decline => "choice-decline",
            Retry => "choice-retry",
            Self::Next => "next-request",
        }
    }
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

fn option_id(options: &[GatewayApprovalOption], key: Decision) -> Option<u8> {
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
        Once => o.effect == Effect::Allow && o.lasts == Lifetime::ThisRequest && !o.allow_always,
        Always => {
            o.effect == Effect::Allow && o.lasts == Lifetime::KeptUntilChanged && o.allow_always
        }
        Decline => o.effect == refusal && short(o),
        Retry | Decision::Next => false,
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
            .any(|(key, _)| option_id(options, *key) == Some(*id)),
        (Offer::ProviderQuestion { .. }, GatewayApprovalAnswer::Question { .. }) => true,
        _ => false,
    }
}

struct Choice {
    decision: Decision,
    label: String,
    /// It works only once the whole request has been on the screen.
    waits: bool,
}

#[derive(Default)]
enum Display {
    #[default]
    Nothing,
    Showing {
        key: DecisionKey,
        request: Box<RequestState>,
        since: u64,
        count: usize,
    },
}
#[derive(Default)]
struct ApprovalDialog {
    display: Display,
    visible: Vec<Decision>,
    selected: Option<Decision>,
    choose_first: bool,
    index: usize,
    move_to: Option<usize>,
    scroll: Cursor,
    read_to_end: bool,
    wrapped: Vec<String>,
    wrapped_width: usize,
    parked: std::collections::BTreeMap<DecisionKey, Box<RequestState>>,
    previous_notice: Option<&'static str>,
    live_revision: u64,
}

#[path = "request_reconcile.rs"]
mod request_reconcile;
#[path = "request_state.rs"]
mod request_state;
use super::approval_visibility::pending_for;
use request_state::RequestState;
impl ApprovalDialog {
    fn render(
        &mut self,
        active: Option<&ActiveSession>,
        state_handle: &crate::SwitchboardPluginState,
        grid: Grid<'_>,
    ) -> Node {
        self.reconcile(active, state_handle);
        let slot = active.and_then(|a| a.approvals.as_ref());
        let paused = active.is_some_and(|s| s.approvals_paused());
        let refreshing = slot.is_some_and(|s| s.is_refreshing());
        let mut lines = Vec::new();
        let mut choices = Vec::new();
        let mut footer = Vec::new();
        let mut heading = "Approvals".to_owned();
        let mut suffix = Vec::new();
        let mut divided = false;
        if paused {
            let message = match active.map(|s| s.connection) {
                Some(agstui_driving_core::ChatConnection::Returning { .. }) => {
                    crate::connection_notice::RETURNING
                }
                Some(agstui_driving_core::ChatConnection::Lost { .. }) => {
                    "The connection is lost. Requests appear again when it is back."
                }
                _ => "Loading approvals...",
            };
            footer.extend(
                grid.wrap(message)
                    .into_iter()
                    .enumerate()
                    .map(|(i, line)| grid.row(format!("connection-{i}"), &line, true)),
            );
            if active.is_some_and(|a| {
                matches!(
                    a.connection,
                    agstui_driving_core::ChatConnection::Lost { .. }
                ) && !a.connection.relay_closed()
            }) {
                footer.push(
                    grid.row("reconnect", "Reconnect", true)
                        .on_click(crate::navigation_actions::tap("switchboard.reconnect")),
                );
            }
        } else if active.is_some_and(|s| s.approvals_slow) {
            lines.extend(grid.wrap("The requests can't be read now. Trying again. The list has taken more than 10 seconds."));
        } else if refreshing {
            lines.extend(grid.wrap("Refreshing approvals..."));
        }
        if !paused
            && let Some(ApprovalListState::Unavailable { reason, .. }) = slot.map(|s| &s.state)
        {
            lines.extend(grid.wrap("Approvals unavailable:"));
            lines.extend(grid.wrap_literal(reason));
        }
        if let (
            Some(session),
            Display::Showing {
                key,
                request,
                count,
                ..
            },
        ) = (active, &mut self.display)
        {
            let pending = pending_for(session, key);
            request.sync(pending);
            let item = &request.offer;
            divided = true;
            if !paused && let Some(notice) = self.previous_notice {
                lines.extend(grid.wrap(notice));
            }
            if self.wrapped_width != grid.width {
                self.wrapped = document(grid, item);
                self.wrapped_width = grid.width;
            }
            if !paused && let Some(reason) = request.refusal() {
                lines.extend(grid.wrap_literal(reason));
            }
            let kind = match item {
                Offer::ProviderApproval { options, .. }
                | Offer::ProviderToolRequest { options, .. } => {
                    if !paused && pending.is_none() {
                        choices.extend(
                            CHOICES
                                .into_iter()
                                .filter(|(key, _)| option_id(options, *key).is_some())
                                .map(|(key, label)| Choice {
                                    decision: key,
                                    label: label.into(),
                                    waits: matches!(key, Once | Always),
                                }),
                        );
                        if choices.is_empty() {
                            footer.push(grid.row("unsupported", "No supported option", false));
                        }
                    }
                    "Approval"
                }
                Offer::NotShown { .. } => "Approval",
                Offer::ProviderQuestion { fields, .. } => {
                    if paused && !request.form.draft().is_empty() {
                        footer.push(grid.row("kept-draft", request.form.draft(), false));
                    }
                    request.form.render(
                        fields,
                        grid,
                        &mut suffix,
                        &mut footer,
                        pending.is_none() && !paused,
                    );
                    "Question"
                }
            };
            if !paused
                && let Some(pending) = pending.filter(|_| !matches!(item, Offer::NotShown { .. }))
            {
                if pending.in_flight {
                    footer.push(grid.row("pending", "Decision pending...", true));
                } else if slot
                    .and_then(|s| s.fresh_items())
                    .and_then(|items| items.get(self.index))
                    == Some(item)
                    && !paused
                    && retry_offered(item, pending)
                {
                    choices.push(Choice {
                        decision: Retry,
                        label: "Retry decision".into(),
                        waits: retry_waits_for_the_end(item, &pending.answer),
                    });
                } else if !retry_offered(item, pending) {
                    footer.push(grid.row("pending", "Answer no longer offered", true));
                }
                if let Some(cause) = &pending.last_error {
                    suffix.extend(grid.wrap_literal(cause));
                }
            }

            heading = if let Offer::ProviderQuestion { fields, .. } = item {
                request.form.heading(fields)
            } else {
                format!("{kind} {}/{}", self.index + 1, count)
            };
            if let Offer::ProviderToolRequest { tool_kind, .. } = item {
                heading.push_str(category(*tool_kind));
            }
            if !paused && !refreshing && *count > 1 {
                choices.push(Choice {
                    decision: Decision::Next,
                    label: "Next".into(),
                    waits: false,
                });
            }
        } else if !paused && lines.is_empty() {
            let empty = slot
                .and_then(|s| s.fresh_items())
                .is_some_and(<[_]>::is_empty)
                && state_handle.interaction().checking_approvals.is_none();
            lines.push(
                if empty {
                    "No waiting requests"
                } else {
                    "Loading approvals..."
                }
                .into(),
            );
        }
        let body = self.wrapped.as_slice();
        let count = lines.len() + body.len() + suffix.len();
        let visible: Vec<_> = choices.iter().map(|choice| choice.decision).collect();
        if visible != self.visible || refreshing || paused {
            self.selected = None;
            self.choose_first = false;
        }
        self.visible = visible;
        let hint = if self.choose_first {
            "Choose first · Esc close"
        } else if self.selected.is_some() {
            "Enter confirm · Esc close"
        } else if !self.visible.is_empty() {
            "← → choose · Esc close"
        } else {
            "Esc close"
        };
        footer.push(grid.row("close", hint, false));
        let controls = usize::from(divided) + choices.len() + footer.len();
        let page = grid.rows.saturating_sub(1 + controls).max(1);
        let offset = if paused || refreshing {
            self.scroll.position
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
        rows.extend(choices.into_iter().map(
            |Choice {
                 decision,
                 label,
                 waits,
             }| {
                let id = decision.node();
                let marker = if self.selected == Some(decision) {
                    "> "
                } else {
                    "  "
                };
                let line = choice_row(
                    grid,
                    format!("{id}-text"),
                    &format!("{marker}{label}"),
                    self.read_to_end || !waits,
                );
                crate::dialog_layout::tappable(id, line)
            },
        ));
        rows.extend(footer);
        Node::column(rows).with_id(NAME)
    }

    fn select(&mut self, event: &Event) -> bool {
        if self.visible.is_empty() {
            return false;
        }
        let index = self
            .visible
            .iter()
            .position(|decision| Some(*decision) == self.selected);
        let len = self.visible.len();
        self.selected = match event {
            Event::Pointer(pointer)
                if pointer.kind == opencode_plugin_abi::interact::PointerKind::Down
                    && pointer.button == Some(opencode_plugin_abi::interact::Button::Left) =>
            {
                self.visible
                    .iter()
                    .copied()
                    .find(|decision| decision.node() == pointer.node)
            }
            _ => match key_name(event) {
                Some("down" | "right") => self
                    .visible
                    .get(index.map_or(0, |i| (i + 1) % len))
                    .copied(),
                Some("up" | "left") => self
                    .visible
                    .get((index.unwrap_or(0) + len - 1) % len)
                    .copied(),
                _ => return false,
            },
        };
        self.choose_first = false;
        true
    }

    fn action(
        &mut self,
        session: &ActiveSession,
        state_handle: &crate::SwitchboardPluginState,
        key: &str,
    ) -> Option<PluginAction> {
        if key != "enter" || session.approvals_paused() {
            return None;
        }
        let Display::Showing {
            key: seen,
            request,
            since,
            ..
        } = &mut self.display
        else {
            return None;
        };
        let selection = self.selected.take();
        if self.visible.iter().any(|item| *item != Decision::Next) && selection.is_none() {
            self.choose_first = true;
            return None;
        }
        if self.move_to.is_some() {
            return None;
        }
        let offer = &request.offer;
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
        let pending = pending_for(session, seen);
        let advancing = pending.is_none()
            && matches!(offer,Offer::ProviderQuestion{fields,..} if !request.form.would_submit(fields));
        if !advancing
            && (self.live_revision != session.live_revision
                || state_handle.clock.as_ref()?().saturating_sub(*since) < 700)
        {
            return None;
        }
        if let Some(pending) = pending {
            let read = self.read_to_end || !retry_waits_for_the_end(offer, &pending.answer);
            return (selection == Some(Retry) && read && retry_offered(offer, pending))
                .then(|| PluginAction::RetryPendingDecision(pending.clone()));
        }
        let answer = match offer {
            Offer::ProviderApproval { .. } | Offer::ProviderToolRequest { .. }
                if matches!(selection, Some(Once | Always)) && !self.read_to_end =>
            {
                return None;
            }
            Offer::ProviderApproval { options, .. }
            | Offer::ProviderToolRequest { options, .. } => GatewayApprovalAnswer::Approval {
                option_id: option_id(options, selection?)?,
            },
            Offer::ProviderQuestion { fields, .. } if selection.is_none() => {
                self.scroll = Cursor::default();
                request.form.answer(fields)?
            }
            Offer::ProviderQuestion { .. } | Offer::NotShown { .. } => return None,
        };
        request.correct();
        Some(PluginAction::Decide {
            key: seen.clone(),
            answer,
        })
    }
}

#[path = "approval_controls.rs"]
mod approval_controls;

pub use approval_controls::register;

#[cfg(test)]
#[path = "scroll_layout_hegel_test.rs"]
mod scroll_layout_hegel;
#[cfg(test)]
#[path = "approval_dialog_surface_test.rs"]
mod tests;
#[cfg(test)]
#[path = "tool_request_lines_test.rs"]
mod tool_tests;

#[cfg(test)]
#[path = "approval_arrival_test.rs"]
mod arrival_tests;
