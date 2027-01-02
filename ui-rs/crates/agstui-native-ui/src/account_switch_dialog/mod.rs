//! One dialog instance per open. Late replies cannot acquire a newer instance's key.
use crate::toast_notices;
use agentstudio_gateway_contract::{
    session_commands_ext_wire::{
        AccountEligibility as Eligibility, AccountSwitchTiming as Timing, SessionAccountOption,
        SessionAccountSwitchState as View,
    },
    session_contract::SessionRef,
};
use agstui_driving_core::account_switch_machine::{
    AccountReply, AccountSwitchEffect as Effect, AccountSwitchEvent as Event,
    AccountSwitchUiState as State, NoticeTone, selectable, transition,
};
use agstui_opencode_transport::SwitchboardTransport;
use agstui_projection::router_reason_words as words;
use opencode_tui::{Route, Tui};
use opencode_tui_ui::{
    confirm::{ConfirmProps, confirm},
    dialog::{DIALOG_LIST_INSET, DialogOptions, DialogSize, HeaderProps, header, layout_with},
    keymap::{KeymapLayer, Slash, TuiCommand},
    motion::Spinner,
    select::{SelectAction, SelectOption, SelectProps, select},
};
use opentui::keymap::Condition;
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    sync::Arc,
};
const TITLE: &str = "Switch session account";
const COMMAND: &str = "switchboard.account";

pub(super) fn safe_label(value: &str) -> String {
    if value.is_empty()
        || value.contains(['@', '/', '\\'])
        || value.chars().any(char::is_control)
        || value
            .split_whitespace()
            .any(|s| s.len() > 36 || s.starts_with("sk-") || s.starts_with("ya29."))
    {
        return "Account".into();
    }
    agstui_projection::SanitizedText::sanitize(value)
        .as_str()
        .chars()
        .take(48)
        .collect()
}
pub(super) fn available(ui: &Tui, source: &SwitchboardTransport) -> bool {
    matches!(&*ui.route(), Route::Session { id } if offered(source.account_switch_supported(id.as_str()), &source.account_switch_state(id.as_str())))
}
fn offered(supported: bool, state: &View) -> bool {
    supported || matches!(state, View::RollbackPending { .. })
}

struct Picker {
    window: Weak<Tui>,
    source: Arc<SwitchboardTransport>,
    context: (u64, SessionRef),
    key: String,
    state: RefCell<State>,
    last_revision: Cell<u64>,
    last_live_revision: Cell<u64>,
    focus_timing: Cell<bool>,
}
pub(super) fn install(ui: &Tui, source: Arc<SwitchboardTransport>) {
    let active = Rc::new(RefCell::new(None::<Rc<Picker>>));
    let receiving = active.clone();
    ui.app
        .on_message(move |_, _: &crate::desktop_actions::Refresh| {
            let current = receiving.borrow().clone();
            if let Some(picker) = current {
                if !picker.live() {
                    receiving.borrow_mut().take();
                    return;
                }
                let live = picker.source.live_revision();
                let renewed = picker.last_live_revision.replace(live) != live;
                if let Some((revision, payload)) =
                    picker.source.versioned_account_event(picker.id())
                    && revision > 0
                    && revision != picker.last_revision.get()
                {
                    picker.last_revision.set(revision);
                    picker.dispatch(Event::FollowStateChanged(payload));
                } else if renewed
                    && matches!(
                        *picker.state.borrow(),
                        State::InProgress { .. } | State::RollbackPending { .. }
                    )
                {
                    picker.confirm_return(live);
                }
            }
        });
    let weak = ui.weak();
    let check = source.clone();
    let enabled = Condition::when(move || weak.upgrade().is_some_and(|ui| available(&ui, &check)));
    let weak = ui.weak();
    let command = TuiCommand::new(COMMAND, move |_, _| {
        let Some(ui) = weak.upgrade() else { return };
        let Route::Session { id } = &*ui.route() else {
            return;
        };
        let Some(context) = source.account_context(id.as_str()) else {
            return;
        };
        let generation = context.0;
        let picker = Rc::new(Picker {
            window: ui.weak(),
            source: source.clone(),
            context,
            key: format!("account-{}", source.account_request_id()),
            state: RefCell::new(State::Closed),
            last_revision: Cell::new(source.account_event_revision(id.as_str())),
            last_live_revision: Cell::new(source.live_revision()),
            focus_timing: Cell::new(false),
        });
        *active.borrow_mut() = Some(picker.clone());
        picker.dispatch(Event::OpenRequested { generation });
    })
    .title(TITLE)
    .group("Session")
    .slash(Slash::new("account"))
    .palette_when(enabled.clone())
    .enabled(enabled);
    ui.keymap
        .install(COMMAND, [KeymapLayer::global(vec![command])]);
}

impl Picker {
    fn id(&self) -> &str {
        &self.context.1.session_id
    }
    fn live(&self) -> bool {
        self.window.upgrade().is_some_and(|ui| {
            ui.dialogs.key().as_ref() == Some(&self.key)
                && matches!(&*ui.route(),Route::Session{id} if id.as_str()==self.id())
                && self.source.account_context(self.id()).as_ref() == Some(&self.context)
        })
    }
    fn confirm_return(self: &Rc<Self>, live: u64) {
        let Some(ui) = self.window.upgrade() else {
            return;
        };
        let source = self.source.clone();
        let (generation, target) = self.context.clone();
        let revision = self.last_revision.get();
        let picker = self.clone();
        let previous = self.state.borrow().clone();
        ui.app.spawn(
            async move {
                source
                    .confirm_returned_account(target, live, revision)
                    .await
            },
            move |_, result| {
                let Some(reply) = result else { return };
                if !picker.live()
                    || picker.source.live_revision() != live
                    || picker.source.account_event_revision(picker.id()) != revision
                    || *picker.state.borrow() != previous
                {
                    return;
                }
                if matches!(reply, AccountReply::Answer(_)) {
                    // The transport already fetched the options for this renewal.
                    picker.state.replace(State::LoadingOptions { generation });
                    picker.dispatch(Event::OptionsAnswered { generation, reply });
                } else if let Some(ui) = picker.window.upgrade() {
                    let state = State::Error {
                        message: "Could not confirm switch status. Reopen /account to check.",
                        retry_request: None,
                    };
                    picker.state.replace(state.clone());
                    picker.present(&ui, state);
                }
            },
        );
    }
    fn dispatch(self: &Rc<Self>, event: Event) {
        let Some(ui) = self.window.upgrade() else {
            return;
        };
        if self.source.account_context(self.id()).as_ref() != Some(&self.context) {
            return;
        }
        let from_follow = matches!(event, Event::FollowStateChanged(_));
        match &event {
            Event::SelectTiming { .. } => self.focus_timing.set(true),
            Event::OpenRequested { .. }
            | Event::OptionsAnswered { .. }
            | Event::SelectProfile { .. } => self.focus_timing.set(false),
            _ => {}
        }
        let (state, effects) = transition(self.state.borrow().clone(), event);
        if state != *self.state.borrow() {
            self.state.replace(state.clone());
            self.present(&ui, state);
        }
        for effect in effects {
            match effect {
                Effect::FetchOptions { generation } => {
                    let picker = self.clone();
                    let source = self.source.clone();
                    let id = self.id().to_owned();
                    ui.app.spawn(
                        async move { source.account_options(&id).await },
                        move |_, reply| {
                            if picker.live() {
                                picker.dispatch(Event::OptionsAnswered { generation, reply });
                            }
                        },
                    );
                }
                Effect::SubmitSwitch {
                    request_id,
                    target_profile_id,
                    timing,
                } => {
                    let picker = self.clone();
                    let source = self.source.clone();
                    let context = self.context.clone();
                    let request = request_id.clone();
                    ui.app.spawn(
                        async move {
                            source
                                .switch_on_attachment(context, request, target_profile_id, timing)
                                .await
                        },
                        move |_, reply| {
                            if picker.live() {
                                picker.dispatch(Event::SwitchAnswered { request_id, reply });
                            }
                        },
                    );
                }
                // The transport refreshes terminal follow events even with the dialog closed.
                Effect::RefreshCapabilities if from_follow => {}
                Effect::RefreshCapabilities => {
                    let source = self.source.clone();
                    let target = self.context.1.clone();
                    ui.app.spawn(
                        async move { source.refresh_picker(Some(target)).await },
                        |_, ()| {},
                    );
                }
                Effect::ShowNotice { tone, text } => match tone {
                    NoticeTone::Success => toast_notices::show_success(&ui, text),
                    NoticeTone::Info => toast_notices::show_info(&ui, text),
                },
                Effect::CloseDialog => {
                    if self.live() {
                        ui.dialogs.clear()
                    }
                }
            }
        }
    }
    fn present(self: &Rc<Self>, ui: &Tui, state: State) {
        let dialog = DialogOptions::new(DialogSize::Large).key(self.key.clone());
        let picker = self.clone();
        match state {
            State::Closed => {}
            State::LoadingOptions { .. } | State::Submitting { .. } | State::InProgress { .. } => {
                let text = match state {
                    State::LoadingOptions { .. } => "Loading accounts",
                    State::InProgress { phase, .. } => words::account_phase(phase),
                    _ => "Switching account",
                };
                ui.dialogs.replace(
                    move |cx| {
                        let spinner = Spinner::new(&cx.app)
                            .color(cx.theme.text.muted)
                            .label(format!("{text}…"));
                        layout_with(
                            cx,
                            &header(cx, HeaderProps::new(TITLE)),
                            &spinner,
                            None,
                            DIALOG_LIST_INSET,
                            1,
                        )
                    },
                    None,
                    dialog,
                );
            }
            State::Choosing {
                options,
                timing,
                selected_profile_id,
            } => {
                let mut rows = Vec::new();
                if options.turn_active {
                    rows.push(SelectOption::new(
                        match timing {
                            Timing::AtTurnEnd => "Timing · At turn end",
                            Timing::CancelActiveTurnAndContinue => {
                                "Timing · Cancel active turn & continue"
                            }
                        },
                        None,
                    ));
                }
                for row in &options.accounts {
                    rows.push(account_row(row, self.source.account_now_ms()));
                }
                ui.dialogs.replace(
                    move |cx| {
                        // The kit drops disabled rows from the list. Keep them visible and
                        // suppress activation for both pointer and keyboard selection.
                        let mut visible = rows.clone();
                        for entry in &mut visible {
                            if entry.disabled {
                                entry.disabled = false;
                                entry.fg = Some(cx.theme.text.muted);
                            }
                        }
                        let mut props = SelectProps::new(TITLE, visible);
                        props.description = options
                            .current_label
                            .as_deref()
                            .map(|s| format!("Account: {}", safe_label(s)));
                        props.focus_target = if picker.focus_timing.get() {
                            Some(None)
                        } else {
                            selected_profile_id.clone().map(Some).or_else(|| {
                                rows.iter()
                                    .find(|r| !r.disabled && r.value.is_some())
                                    .map(|r| r.value.clone())
                            })
                        };
                        let picker = picker.clone();
                        let rows = rows.clone();
                        props.on_select = Some(Rc::new(move |row| {
                            if !picker.live()
                                || rows
                                    .iter()
                                    .any(|entry| entry.value == row.value && entry.disabled)
                            {
                                return;
                            }
                            if let Some(profile_id) = row.value.clone() {
                                picker.focus_timing.set(false);
                                let state = picker.state.replace(State::Closed);
                                picker.state.replace(
                                    transition(state, Event::SelectProfile { profile_id }).0,
                                );
                                picker.dispatch(Event::RequestSwitch {
                                    request_id: picker.source.account_request_id(),
                                });
                            } else {
                                let timing = match timing {
                                    Timing::AtTurnEnd => Timing::CancelActiveTurnAndContinue,
                                    Timing::CancelActiveTurnAndContinue => Timing::AtTurnEnd,
                                };
                                picker.dispatch(Event::SelectTiming { timing });
                            }
                        }));
                        select(cx, props).0
                    },
                    None,
                    dialog,
                );
            }
            State::ConfirmingWarnings {
                warnings,
                target_label,
                ..
            } => {
                let message = format!(
                    "Switch to {}?\n{}",
                    safe_label(&target_label),
                    warnings
                        .iter()
                        .map(words::account_warning)
                        .collect::<Vec<_>>()
                        .join("\n")
                );
                let callback = |confirm_switch: bool| {
                    let picker = self.clone();
                    Rc::new(move || {
                        let Some(ui) = picker.window.upgrade().filter(|_| picker.live()) else {
                            return;
                        };
                        let owner = picker.clone();
                        ui.app.defer(move |_| {
                            let Some(ui) = owner.window.upgrade() else {return};
                            if ui.dialogs.is_open() || !matches!(&*ui.route(), Route::Session {id} if id.as_str()==owner.id()) {
                                return;
                            }
                            let event=if confirm_switch {
                                Event::ConfirmWarnings{request_id:owner.source.account_request_id()}
                            } else {
                                Event::CancelConfirmation
                            };
                            owner.dispatch(event);
                        });
                    }) as Rc<dyn Fn()>
                };
                let props = ConfirmProps {
                    title: TITLE.into(),
                    message,
                    confirm_label: Some("Switch anyway".into()),
                    cancel_label: Some("Back".into()),
                    on_confirm: Some(callback(true)),
                    on_cancel: Some(callback(false)),
                    ..Default::default()
                };
                ui.dialogs
                    .replace(move |cx| confirm(cx, props.clone()), None, dialog);
            }
            other => {
                use agentstudio_gateway_contract::session_commands_ext_wire::AccountSwitchRefusalCode as Code;
                let (message, action) = match other {
                    State::RollbackPending { .. } => (
                        "Could not finish switching and restoring the old account yet. Prompts are paused until restore finishes.",
                        Some(("Retry rollback", Event::RetryRollback)),
                    ),
                    State::Stalled { .. } => (
                        words::account_refusal(Code::TurnStalledUseCancelAndContinue),
                        Some((
                            "Cancel active turn & continue",
                            Event::UseCancelAndContinue {
                                request_id: self.source.account_request_id(),
                            },
                        )),
                    ),
                    State::WaitingForLock => (
                        "Another process is still using this chat’s files. Nothing changed. Try again in a moment.",
                        Some((
                            "Reload accounts",
                            Event::OpenRequested {
                                generation: self.context.0,
                            },
                        )),
                    ),
                    State::Error {
                        message,
                        retry_request,
                    } => (
                        message,
                        retry_request.map(|_| ("Retry switch", Event::RetryUncertain)),
                    ),
                    State::Unavailable { reason: Some(code) } => {
                        (words::account_refusal(code), None)
                    }
                    State::OlderRouter => ("Update the Router to switch accounts.", None),
                    _ => ("Account switching is unavailable for this session.", None),
                };
                ui.dialogs.replace(
                    move |cx| {
                        let title = action.as_ref().map_or("Close", |(title, _)| *title);
                        let mut props = SelectProps::new(TITLE, vec![SelectOption::new(title, ())]);
                        props.description = Some(message.into());
                        props.render_filter = false;
                        let owner = picker.clone();
                        let act = action.clone();
                        props.on_select = Some(Rc::new(move |_| {
                            if owner.live() {
                                owner.dispatch(
                                    act.clone()
                                        .map_or(Event::CloseRequested, |(_, event)| event),
                                );
                            }
                        }));
                        if let Some((label, Event::RetryRollback)) = action.as_ref() {
                            let owner = picker.clone();
                            let mut retry = SelectAction::new(
                                "switchboard.account.retry",
                                *label,
                                move |_: &SelectOption<()>| {
                                    if owner.live() {
                                        owner.dispatch(Event::RetryRollback);
                                    }
                                },
                            );
                            retry.bind = Some("r".into());
                            props.actions.push(retry);
                        }
                        select(cx, props).0
                    },
                    None,
                    dialog,
                );
            }
        }
    }
}
fn account_row(row: &SessionAccountOption, now: u64) -> SelectOption<Option<String>> {
    let mut entry = SelectOption::new(safe_label(&row.label), Some(row.profile_id.clone()));
    entry.disabled = !selectable(row);
    entry.current = row.is_current;
    let badge = if row.is_current {
        "Current"
    } else {
        match row.eligibility {
            Eligibility::Eligible => "Eligible",
            Eligibility::FloorProtected => "Below floor",
            Eligibility::Exhausted { .. } => "Exhausted",
            Eligibility::Cooldown { .. } => "Cooling down",
            Eligibility::Disabled => "Disabled",
            Eligibility::AuthRequired => "Sign in required",
        }
    };
    let Some(q) = &row.quota_summary else {
        return entry.description(format!("{badge} · Quota unknown"));
    };
    entry.description = Some(if q.stale {
        format!("{badge} · stale")
    } else {
        badge.to_owned()
    });
    let mut parts = Vec::new();
    if let Some(points) = q.remaining_basis_points {
        let filled = usize::from(points.min(10000) / 2000);
        parts.push(format!(
            "{}{} {}%",
            "█".repeat(filled),
            "░".repeat(5 - filled),
            points / 100
        ));
    }
    if let Some(floor) = q.floor_basis_points {
        parts.push(format!("floor {}%", floor / 100));
    }
    if let Some(reset) = q.reset_at_ms.and_then(|t| u64::try_from(t).ok()) {
        let minutes = reset.saturating_sub(now).div_ceil(60000);
        parts.push(reset_countdown(minutes));
    }
    if !parts.is_empty() {
        let mut detail = parts.join(" · ");
        // The native list has 38 cells for details on a 48-column terminal.
        if detail.chars().count() > 38 {
            detail = detail.replace("resets in ", "resets ");
        }
        if detail.chars().count() > 38 {
            detail = detail.replace(" · ", " ");
        }
        entry.details.push(detail);
    }
    entry
}

fn reset_countdown(minutes: u64) -> String {
    let (whole, unit, remainder, smaller) = match minutes {
        0 => return "reset due".into(),
        1..=59 => return format!("resets in {minutes}m"),
        60..=1439 => (minutes / 60, "h", minutes % 60, "m"),
        _ => (minutes / 1440, "d", minutes / 60 % 24, "h"),
    };
    if remainder == 0 {
        format!("resets in {whole}{unit}")
    } else {
        format!("resets in {whole}{unit} {remainder}{smaller}")
    }
}

#[cfg(test)]
#[path = "account_switch_dialog_test.rs"]
mod tests;
