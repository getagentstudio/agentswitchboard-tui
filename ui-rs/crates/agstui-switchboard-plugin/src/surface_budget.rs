use super::{
    ApprovalListState, CommandKind, NO_APPROVAL_SOURCE, PluginHandle, RECONNECT,
    approval_dialog_surface, command_label,
};
use crate::{ActiveSession, ScreenSnapshot, SwitchboardPluginState};
use agentstudio_gateway_contract::local_approval_wire::GatewayWaitingApproval as Offer;
use agstui_driving_core::{ChatConnection, LossCause};
use agstui_projection::{SanitizedText, router_reason_words::LOGIN_REQUIRED};
use opencode_plugin_abi::{Click, Node, Placement, Read, Render, Setup, Span};
use std::cell::RefCell;

const LOST: &str = "Connection lost. Coming back by itself.";
const CLOSED: &str = "Connection closed. Restart agstui.";

#[derive(Default)]
struct Delay {
    lost_visible: bool,
    current: Option<(String, &'static str, u64)>,
}

impl Delay {
    fn elapsed(
        &mut self,
        id: &str,
        label: &'static str,
        now: u64,
        state: &SwitchboardPluginState,
    ) -> u64 {
        if let Some((previous, kind, start)) = &self.current
            && previous == id
            && *kind == label
        {
            return now.saturating_sub(*start);
        }
        self.lost_visible = false;
        if let Some(schedule) = &state.wake_after
            && let Some(waker) = state.interaction().waker.clone()
        {
            schedule(if label == "Router" { 30001 } else { 2000 }, waker);
        }
        self.current = Some((id.into(), label, now));
        0
    }
}

fn line(read: &dyn Read, width: u16, text: &str, click: Option<Click>) -> Render {
    let limit = u32::from(if width == 0 && read.info().size.0 == 0 {
        48
    } else if width == 0 {
        read.info().size.0.saturating_sub(6).max(1)
    } else {
        width
    });
    let safe = SanitizedText::sanitize(text);
    let mut text = safe
        .as_str()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if text.is_empty() || limit == 0 {
        return Render::Hide;
    }
    if read.measure(&text).cells > limit {
        let mut end = 0;
        for (start, ch) in text.char_indices() {
            let next = start + ch.len_utf8();
            if read.measure(text.get(..next).unwrap_or_default()).cells >= limit {
                break;
            }
            end = next;
        }
        text.truncate(end);
        text.push('…');
    }
    let mut span = Span::new(text);
    span.fg = Some("text.muted".into());
    let mut row = Node::text([span]);
    if let Some(click) = click {
        row = row.on_click(click);
    }
    Render::Show(Node::column(vec![row]))
}

fn approval(active: &ActiveSession) -> Option<String> {
    if active.approvals_paused() {
        return None;
    }
    let item = match &active.approvals.as_ref()?.state {
        ApprovalListState::Ready { items, .. } => items.first()?,
        ApprovalListState::Unavailable { reason, .. } if reason != NO_APPROVAL_SOURCE => {
            return Some(
                active
                    .approvals
                    .as_ref()?
                    .retry_notice()
                    .unwrap_or_else(|| "Approvals unavailable".into()),
            );
        }
        _ => return None,
    };
    let need = match item {
        Offer::ProviderApproval { .. } | Offer::ProviderToolRequest { .. } => "approval needed",
        Offer::ProviderQuestion { .. } => "input needed",
        Offer::NotShown { .. } => return Some("Approvals unavailable".into()),
    };
    let agent = match active.target.endpoint.endpoint_id.as_str() {
        "claude-local" => "Claude",
        "codex-local" => "Codex",
        "antigravity-local" => "Antigravity",
        "cursor-local" => "Cursor",
        _ => "Agent",
    };
    Some(format!("{agent} asks: {need}"))
}

fn session(
    state: &SwitchboardPluginState,
    read: &dyn Read,
    id: Option<&str>,
    width: u16,
    delay: &mut Delay,
    form_active: bool,
) -> Render {
    let screen = state.snapshot();
    let now = state.clock.as_ref().map_or(0, |clock| clock());
    let show = |text: &str, action| line(read, width, text, action);
    let active = screen
        .active
        .as_ref()
        .filter(|a| id.is_none_or(|id| id == a.target.session_id));
    let session = id
        .or_else(|| active.map(|a| a.target.session_id.as_str()))
        .unwrap_or_default();
    if screen.closed_relay_at_ms.is_some() || active.is_some_and(|a| a.connection.relay_closed()) {
        delay.current = None;
        return show(CLOSED, None);
    }
    // The follow can end before OpenCode paints its idle state.
    let opencode_running = read
        .session(session)
        .is_some_and(|s| s.status == opencode_plugin_abi::SessionStatus::Running);
    if let Some(active) = active
        && active.closed
        && !active.archived
        && !active.connection.live()
    {
        delay.current = None;
        return if !opencode_running && state.interaction().published_controls.matches(active) {
            show("Chat closed. Enter to reopen.", None)
        } else {
            Render::Hide
        };
    }
    if let Some(active) = active
        && !active.connection.live()
    {
        let was_lost = delay.lost_visible
            && delay
                .current
                .as_ref()
                .is_some_and(|(id, _, _)| id == session);
        let kind = if matches!(
            active.connection,
            ChatConnection::Lost {
                cause: LossCause::Router,
                ..
            }
        ) {
            "Router"
        } else {
            LOST
        };
        let elapsed = delay.elapsed(session, kind, now, state);
        delay.lost_visible = was_lost || matches!(active.connection, ChatConnection::Lost { .. });
        let message = match active.connection {
            ChatConnection::Returning { .. } if !delay.lost_visible && elapsed < 2000 => {
                return Render::Hide;
            }
            ChatConnection::Lost {
                cause: LossCause::Router,
                ..
            } if elapsed > 30000 => "Router unreachable. Retrying…",
            _ => LOST,
        };
        if matches!(active.connection, ChatConnection::Lost { .. }) {
            return show(message, Some(crate::navigation_actions::tap(RECONNECT)));
        }
        return show(message, None);
    }
    if active.is_some()
        && let Some((message, recover)) = &screen.account_progress
    {
        return show(
            message,
            recover.then(|| Click::command("switchboard.account")),
        );
    }
    let transient = transient(active, opencode_running);
    let ready = transient.is_some_and(|label| delay.elapsed(session, label, now, state) >= 2000);
    if transient.is_none() {
        delay.current = None;
    }
    if !form_active && let Some(message) = active.and_then(approval) {
        return show(
            &message,
            Some(Click::command(approval_dialog_surface::NAME)),
        );
    }
    if let Some((_, message)) = screen
        .admission_notice
        .as_ref()
        .filter(|(key, _)| id.is_none_or(|id| id == key))
    {
        return show(message, None);
    }
    if let Some(active) = active {
        if active.archived {
            return show("Chat archived. Read-only.", None);
        }
        if let Some(message) = prompt_notice(state, read, &screen, id, width) {
            return show(&message, None);
        }
        // A snapshot can precede its wake. Never advertise controls the host still disables.
        if !state.interaction().published_controls.matches(active) {
            return Render::Hide;
        }
        if let Some(title) = crate::session_controls::waiting_title(active) {
            return show(
                &title,
                Some(crate::navigation_actions::tap(
                    "switchboard.waiting_prompts",
                )),
            );
        }
        if active.closed {
            return if opencode_running {
                Render::Hide
            } else {
                show("Chat closed. Enter to reopen.", None)
            };
        }
    }
    if let Some(label) = transient.filter(|_| ready) {
        return show(label, None);
    }
    if active.is_some()
        && let Some((label, supported)) = &screen.account
    {
        return show(
            &format!("Account: {label}"),
            supported.then(|| Click::command("switchboard.account")),
        );
    }
    Render::Hide
}

fn prompt_notice(
    state: &SwitchboardPluginState,
    read: &dyn Read,
    screen: &ScreenSnapshot,
    id: Option<&str>,
    width: u16,
) -> Option<String> {
    screen
        .send_block
        .map(String::from)
        .or_else(|| state.prompt_wait_line(id, read.info().size.0))
        .or_else(|| state.prompt_reason(read, id))
        .or_else(|| screen.recovery_notice.clone())
        .or_else(|| screen.mode_wait.map(String::from))
        .or_else(|| screen.file_line.clone())
        .or_else(|| {
            let active = screen.active.as_ref()?;
            let command = active.commands.iter().rev().find(|c| {
                !matches!(
                    c.kind,
                    CommandKind::SideChat | CommandKind::CloseSideChat | CommandKind::Interrupt
                )
            })?;
            let label = command_label(command, active, width <= 48);
            match label.as_str() {
                "Ready" | "Running" | "Read" | "Checking" | "Checking status…" => None,
                "Queued" if active.has_waiting_prompts() => None,
                _ => Some(label),
            }
        })
}

fn transient(active: Option<&ActiveSession>, opencode_running: bool) -> Option<&'static str> {
    let Some(a) = active else {
        return Some("Opening chat…");
    };
    if a.commands
        .iter()
        .any(|c| c.stopping_turn(&a.target, a.running_turn_id.as_deref()))
    {
        return Some("Stopping…");
    }
    if a.turn_unresolved || a.running_turn_id.is_none() && opencode_running {
        return Some("Checking turn status…");
    }
    (!a.transcript_ready).then_some("Loading chat…")
}

pub(super) fn register(setup: &mut Setup<'_>, handle: PluginHandle) {
    let form_active = crate::plugin_binding::form_active();
    let delay = RefCell::new(Delay::default());
    let chat = handle.clone();
    let slot = Placement::append("session.composer.top");
    setup.sized(slot.clone());
    setup.slot(slot, move |read, input, _| {
        session(
            chat.state(),
            read,
            input.session_id.as_deref(),
            input.width,
            &mut delay.borrow_mut(),
            form_active(),
        )
    });
    let footer = Placement::append("home.footer");
    setup.sized(footer.clone());
    setup.slot(footer, move |read, input, _| {
        let state = handle.state();
        let screen = state.snapshot();
        let width = input.width;
        if screen.closed_relay_at_ms.is_some() {
            return line(read, width, CLOSED, None);
        }
        if let Some(message) = state
            .prompt_wait_line(None, read.info().size.0)
            .or_else(|| state.prompt_reason(read, None))
        {
            return line(read, width, &message, None);
        }
        if let agstui_driving_core::SessionListViewState::Error { message, .. } = &screen.sessions
            && message == LOGIN_REQUIRED
        {
            // Home mounts a full-width footer before the slot reports its size.
            let width = if width == 0 {
                read.info().size.0
            } else {
                width
            };
            let notice = if usize::from(width) >= LOGIN_REQUIRED.len() {
                LOGIN_REQUIRED
            } else {
                "Signed out · Run: codex-router central login"
            };
            return line(read, width, notice, None);
        }
        screen.start_location.map_or(Render::Hide, |label| {
            line(read, width, &label, Some(Click::command("open.menu")))
        })
    });
}

#[cfg(test)]
#[path = "surface_budget_test.rs"]
mod tests;
