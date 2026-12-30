//! Home owns a pending Enter only while this draft and destination stay current.
use agstui_opencode_transport::{HomeTarget, READ_FAILED, SwitchboardTransport};
use opencode_tui::{Route, Tui, features::location};
use opentui::keymap::{Command, Disposer, Layer};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};

struct Pending {
    shown: Option<ShownChoice>,
    wait: Rc<crate::prompt_wait::PromptWait>,
    target: Option<HomeTarget>,
}
struct CarriedAgent {
    provider: String,
    target: Option<HomeTarget>,
}

impl CarriedAgent {
    fn capture(ui: &Tui, source: &SwitchboardTransport) -> Option<Self> {
        Some(Self {
            provider: ui.local.agent()?.model?.provider_id.0,
            target: source.home_target(),
        })
    }
}

struct HomeSend {
    agent: RefCell<Option<CarriedAgent>>,
    started: RefCell<Option<CarriedAgent>>,
    handle: agstui_switchboard_plugin::PluginHandle,
    pending: RefCell<Option<Rc<Pending>>>,
    replaying: Cell<bool>,
    notice: RefCell<Option<String>>,
    source: Arc<SwitchboardTransport>,
    rejected: RefCell<Option<RejectedChoice>>,
}
type Hold = Rc<HomeSend>;

#[path = "notices/delivery_notices.rs"]
mod delivery_notices;
#[path = "home_program.rs"]
mod home_program;
use home_program::{RejectedChoice, apply_home_agent, guard_program};

struct ShownChoice {
    agent: String,
    provider: String,
}

impl ShownChoice {
    fn capture(ui: &Tui, source: &SwitchboardTransport) -> Option<Self> {
        let agent = ui.local.agent()?;
        if source.home_offers_agent(agent.id.as_str()) != Some(true)
            || agent
                .model
                .as_ref()
                .is_none_or(|model| model.id != "default")
        {
            return None;
        }
        Some(Self {
            agent: agent.id.to_string(),
            provider: agent.model?.provider_id.0,
        })
    }

    fn restore(&self, ui: &Tui, source: &SwitchboardTransport) -> Result<(), String> {
        if source.home_offers_agent(&self.agent) == Some(false)
            || !ui
                .local
                .agents()
                .iter()
                .any(|a| a.id.as_str() == self.agent)
        {
            return Err(format!(
                "{} isn't available on this Mac now. Choose again.",
                self.agent
            ));
        }
        if ui.local.agent().is_none_or(|a| a.id.as_str() != self.agent) {
            ui.local.set_agent(&self.agent);
        }
        // A list can remove or restore the model between Enter and submit.
        // Resolve intent against the joined list, never replay a fallback.
        let (model, effort) = source.home_choice(&self.provider).unwrap_or_default();
        if let Some(crate::selection_recovery::MissingChoice::Model) =
            crate::selection_recovery::apply_home_choice(ui, &self.provider, model, effort)
        {
            let name = source
                .reset_home_choice(&self.provider)
                .unwrap_or_else(|| "That choice".into());
            return Err(format!(
                "{name} isn't offered now. Choose a model, or press Enter to use Default."
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HomeEnd {
    Sent,
    Replaced,
    Refused(String),
}

#[cfg(test)]
thread_local! {
    pub(crate) static ENDINGS: RefCell<Vec<HomeEnd>> = const { RefCell::new(Vec::new()) };
}

impl HomeEnd {
    fn report(self, ui: Option<&Tui>) {
        #[cfg(test)]
        ENDINGS.with_borrow_mut(|events| events.push(self.clone()));
        if let (Some(ui), Self::Refused(reason)) = (ui, self) {
            crate::toast_notices::show_error(ui, reason);
        }
    }
}

impl HomeSend {
    fn end(&self, ui: Option<&Tui>, end: HomeEnd) {
        if let Some(send) = self.pending.take() {
            let active = send.wait.finish();
            let home = ui.filter(|ui| matches!(*ui.route(), Route::Home) && !ui.dialogs.is_open());
            if active
                && let HomeEnd::Refused(message) = &end
                && self.source.prompt_loss_reason(None).is_none()
            {
                let draft = ui
                    .filter(|ui| matches!(*ui.route(), Route::Home))
                    .and_then(|ui| ui.textarea.borrow().as_ref().map(|a| a.text()));
                self.handle.state().explain_prompt(
                    None,
                    draft.as_deref().unwrap_or(&send.wait.text),
                    message,
                );
            }
            // The footer owns relay loss. A toast can race the cached wait.
            if self.source.relay_is_closed()
                && matches!(&end, HomeEnd::Refused(reason) if reason == agstui_opencode_transport::DISCONNECTED)
                && home.is_some_and(|ui| {
                    ui.textarea
                        .borrow()
                        .as_ref()
                        .is_some_and(|area| !area.text().is_empty())
                })
            {
                end.report(None);
                return;
            }
            if let HomeEnd::Refused(reason) = &end
                && ui.is_some()
                && home.is_none()
            {
                self.notice.replace(Some(reason.clone()));
                end.report(None);
            } else {
                // Let the host invalidate the cached wait slot before showing a refusal.
                if let (Some(ui), HomeEnd::Refused(_)) = (ui, &end) {
                    let window = ui.weak();
                    ui.app
                        .defer(move |_| end.report(window.upgrade().as_deref()));
                } else {
                    end.report(ui);
                }
            }
        }
    }

    fn owns(&self, send: &Rc<Pending>) -> bool {
        self.pending
            .borrow()
            .as_ref()
            .is_some_and(|p| Rc::ptr_eq(p, send))
    }
}

fn enter(ui: &Tui, source: &Arc<SwitchboardTransport>, hold: &Hold) {
    if !matches!(&*ui.route(), Route::Home) {
        return;
    }
    let Some(text) = ui.textarea.borrow().as_ref().map(|area| area.text()) else {
        crate::toast_notices::show_error(ui, READ_FAILED);
        return;
    };
    if text.trim().is_empty() {
        return;
    }
    hold.end(Some(ui), HomeEnd::Replaced);
    if let Some(reason) = crate::slash_commands::home_refusal(ui, &text) {
        crate::prompt_reason::refuse(ui, reason);
        return;
    }
    if let Some(reason) = hold
        .rejected
        .borrow()
        .as_ref()
        .filter(|choice| choice.epoch == crate::composer_navigation::edit_epoch(ui))
        .map(|choice| choice.reason.clone())
    {
        return crate::prompt_reason::refuse(ui, reason);
    }
    if let Some(reason) = source.prompt_loss_reason(None) {
        return HomeEnd::Refused(reason).report(Some(ui));
    }
    let pending = Rc::new(Pending {
        wait: crate::prompt_wait::PromptWait::begin(ui, source, &hold.handle, text),
        target: source.home_target(),
        shown: ShownChoice::capture(ui, source).filter(|_| hold.agent.borrow().is_none()),
    });
    hold.pending.replace(Some(pending.clone()));
    read_choices(ui, source, hold, pending, source.home_list_deadline());
}

fn read_choices(
    ui: &Tui,
    source: &Arc<SwitchboardTransport>,
    hold: &Hold,
    pending: Rc<Pending>,
    mut deadline: agentstudio_link_core::LinkSleep,
) {
    let mut at = location::active(ui);
    if let Some(folder) = source.start_folder() {
        at.directory = folder;
    }
    let replaced = source.watch_home_list();
    let reads = source
        .home_is_current()
        .then(|| SwitchboardTransport::read_home_choices(&ui.data, &at));
    let waiting = reads.is_none();
    let owner = source.clone();
    let ready = async move {
        match reads {
            Some(reads) => reads.await,
            None => owner.wait_for_home().await,
        }
    };
    let window = ui.weak();
    let source = source.clone();
    let hold = hold.clone();
    ui.app.spawn(
        async move {
            tokio::select! {
                biased;
                () = &mut deadline => None,
                complete = ready => Some((complete, deadline)),
            }
        },
        move |_, answer| {
            if hold.owns(&pending) {
                let Some(ui) = window.upgrade() else {
                    return hold.end(
                        None,
                        HomeEnd::Refused("Not sent: the window closed.".into()),
                    );
                };
                let text = ui.textarea.borrow().as_ref().map(|area| area.text());
                let end = if !matches!(*ui.route(), Route::Home) || ui.dialogs.is_open() {
                    HomeEnd::Refused(INTERRUPTED.into())
                } else if let Some(reason) = source.prompt_loss_reason(None) {
                    HomeEnd::Refused(reason)
                } else if !pending.wait.active() {
                    HomeEnd::Refused(INTERRUPTED.into())
                } else if text
                    .as_ref()
                    .is_some_and(|value| !value.starts_with(&pending.wait.text))
                {
                    HomeEnd::Refused(CHANGED.into())
                } else if text.is_none() {
                    HomeEnd::Refused(READ_FAILED.into())
                } else if let Some((complete, deadline)) = answer {
                    if replaced(&source) && source.home_is_current() {
                        return read_choices(&ui, &source, &hold, pending, deadline);
                    }
                    if !complete || source.catalog_notice().is_some() {
                        let reason = source
                            .catalog_notice()
                            .unwrap_or_else(|| READ_FAILED.into());
                        source.retry_home_catalog();
                        HomeEnd::Refused(reason)
                    } else if waiting
                        || !source.home_is_current()
                        || source
                            .start_folder()
                            .is_some_and(|folder| folder != at.directory)
                    {
                        return read_choices(&ui, &source, &hold, pending, deadline);
                    } else if pending.target.as_ref().is_some_and(|before| {
                        source
                            .home_target()
                            .as_ref()
                            .is_none_or(|now| !before.permits(now))
                    }) {
                        HomeEnd::Refused("The destination changed. Choose again.".into())
                    } else {
                        if at != location::active(&ui) {
                            location::navigate_home(&ui, Some(source.record_home(at)));
                        }
                        return submit_ready(&ui, &source, &hold, &pending);
                    }
                } else {
                    HomeEnd::Refused(READ_FAILED.into())
                };
                hold.end(Some(&ui), end);
            }
        },
    );
}

const CHANGED: &str = "Not sent: the text changed. Press Enter again.";
const INTERRUPTED: &str = "Not sent: the wait ended. Press Enter again.";

fn submit_ready(ui: &Tui, source: &Arc<SwitchboardTransport>, hold: &HomeSend, pending: &Pending) {
    apply_home_agent(ui, source, hold);
    if let Some(shown) = &pending.shown
        && let Err(reason) = shown.restore(ui, source)
    {
        return hold.end(Some(ui), HomeEnd::Refused(reason));
    }
    if !ui.local.catalog_ready() || ui.local.agent().is_none() || ui.local.selection().is_none() {
        return hold.end(Some(ui), HomeEnd::Refused(READ_FAILED.into()));
    }
    let Some(area) = ui.textarea.borrow().clone() else {
        return hold.end(Some(ui), HomeEnd::Refused(READ_FAILED.into()));
    };
    let draft = area.text();
    let Some(rest) = draft.strip_prefix(&pending.wait.text) else {
        return hold.end(Some(ui), HomeEnd::Refused(CHANGED.into()));
    };
    if !rest.is_empty() {
        use opencode_tui_ui::prompt_input::{end, offset_at, replace};
        let split = offset_at(&area, pending.wait.text.len());
        replace(&area, split, end(&area), "");
        if area.text() != pending.wait.text {
            area.set_text(&draft);
            return hold.end(Some(ui), HomeEnd::Refused(CHANGED.into()));
        }
    }
    // Dispatch can synchronously leave Home. Detach before the route observer runs.
    hold.pending.take();
    pending.wait.finish();
    hold.replaying.set(true);
    let before = (!rest.is_empty()).then(|| crate::prompt_delivery::creating_chats(ui));
    // A refusal before the first report can leave the prior chat's agent on screen.
    hold.started.replace(CarriedAgent::capture(ui, source));
    let sent = ui.keymap.dispatch("prompt.submit", None);
    hold.replaying.set(false);
    let outcome = if sent == opentui::keymap::RunResult::Ok && area.text().is_empty() {
        if let Some(before) = before {
            if let Some(id) = crate::prompt_delivery::creating_chats(ui)
                .into_iter()
                .find(|id| !before.contains(id))
            {
                crate::prompt_delivery::carry_typing(
                    ui,
                    source.clone(),
                    &id,
                    pending.wait.text.clone(),
                    rest.to_owned(),
                );
            } else {
                area.insert(rest);
            }
        }
        HomeEnd::Sent
    } else {
        if !rest.is_empty() {
            area.insert(rest);
        }
        HomeEnd::Refused(READ_FAILED.into())
    };
    if let HomeEnd::Refused(reason) = &outcome {
        hold.started.take();
        crate::prompt_reason::remember(ui, reason);
    }
    outcome.report(Some(ui));
}

pub(super) fn install(
    tui: &Tui,
    transport: Arc<SwitchboardTransport>,
    handle: agstui_switchboard_plugin::PluginHandle,
) -> (Disposer, Disposer, [Disposer; 2], Disposer) {
    let hold = Rc::new(HomeSend {
        handle,
        agent: Default::default(),
        started: Default::default(),
        pending: Default::default(),
        replaying: Default::default(),
        notice: Default::default(),
        source: transport.clone(),
        rejected: Default::default(),
    });
    delivery_notices::install(tui, hold.clone());
    let window = tui.weak();
    let cancel = hold.clone();
    let was_home = Cell::new(matches!(*tui.route(), Route::Home));
    let leave = tui.keymap.keymap().on_state(move || {
        let Some(ui) = window.upgrade() else { return };
        let home = matches!(*ui.route(), Route::Home);
        if !was_home.replace(home) && home {
            home_program::reset_start_mode(&ui, &cancel);
        }
        // Closing a failed provisional tab can briefly select its neighbour.
        if cancel.started.borrow().is_some()
            && let Route::Session { id } = &*ui.route()
            && !ui.data.read(|s| s.is_creating(id))
            && !cancel.source.is_starting(id.as_str())
            && !cancel.source.failed_start(id.as_str())
            && !crate::attachment_editor::returning_draft(&ui)
        {
            cancel.started.take();
        }
        if !home || ui.dialogs.is_open() {
            cancel.end(Some(&ui), HomeEnd::Refused(INTERRUPTED.into()));
            if !home {
                cancel.agent.take();
            }
            cancel.rejected.take();
        } else if let Some(reason) = cancel.notice.take() {
            crate::toast_notices::show_error(&ui, reason);
        }
    });
    let window = tui.weak();
    let source = transport.clone();
    let carry = hold.clone();
    let last_agent = RefCell::new(tui.local.agent().map(|a| a.id.to_string()));
    let catalog = tui.local.subscribe(move || {
        if let Some(ui) = window.upgrade() {
            let current = ui.local.agent().map(|a| a.id.to_string());
            let prior = last_agent.replace(current.clone());
            if matches!(*ui.route(), Route::Home)
                && prior.is_some()
                && current.is_some()
                && prior != current
            {
                carry.handle.state().clear_prompt_reason();
            }
            apply_home_agent(&ui, &source, &carry);
            guard_program(&ui, &carry);
        }
    });
    // A lost relay cannot finish the list reads. A changed destination no
    // longer owns the send. Neither depends on the metadata deadline.
    let window = tui.weak();
    let pending = hold.clone();
    let source = transport.clone();
    tui.app
        .on_message(move |_, _: &crate::desktop_actions::Refresh| {
            let Some(ui) = window.upgrade() else { return };
            apply_home_agent(&ui, &source, &pending);
            if pending.pending.borrow().is_none() {
                return;
            }
            if let Some(reason) = source.prompt_loss_reason(None) {
                pending.end(Some(&ui), HomeEnd::Refused(reason));
            } else if pending.pending.borrow().as_ref().is_some_and(|send| {
                send.target
                    .as_ref()
                    .zip(source.home_target().as_ref())
                    .is_some_and(|(before, now)| before.chosen_another(now))
            }) {
                pending.end(
                    Some(&ui),
                    HomeEnd::Refused("The destination changed. Choose again.".into()),
                );
            } else if pending
                .pending
                .borrow()
                .as_ref()
                .is_some_and(|send| !send.wait.active())
            {
                pending.end(Some(&ui), HomeEnd::Refused(INTERRUPTED.into()));
            }
        });
    // On Home there is no running turn. Queue does what Enter would do,
    // including selection when a completion list owns Enter.
    let start = transport.clone();
    let pending = hold.clone();
    let gate = crate::prompt_delivery::bind(
        tui,
        4,
        |ui| matches!(&*ui.route(), Route::Home),
        move |ui, _| {
            if pending.replaying.get() {
                return false;
            }
            if ui.keymap.mode() == "autocomplete" {
                ui.keymap.dispatch("prompt.autocomplete.select", None);
            } else if start.needs_workspace() {
                ui.keymap.dispatch("switchboard.start.choose", None);
            } else {
                enter(ui, &start, &pending);
            }
            true
        },
    );
    let window = tui.weak();
    let choice = hold.clone();
    let destination = transport.clone();
    let mut commands =
        Layer::new()
            .priority(4)
            .command(Command::new("switchboard.start.submit", move |_| {
                if let Some(ui) = window.upgrade() {
                    enter(&ui, &transport, &hold);
                }
            }));
    // Preserve the host's bindings and metadata. A keyboard or named cycle
    // is an explicit choice even when it doesn't open a dialog.
    for name in ["agent.cycle", "agent.cycle.reverse"] {
        let preference = choice.clone();
        let window = tui.weak();
        let catalog = destination.clone();
        let action = Command::new(name, move |_| {
            preference.handle.state().clear_prompt_reason();
            preference.agent.take();
            preference.started.take();
            let Some(ui) = window.upgrade() else {
                return false;
            };
            let choices = ui.local.agents();
            let Some(current) = ui.local.agent() else {
                return false;
            };
            let Some(index) = choices.iter().position(|item| item.id == current.id) else {
                return false;
            };
            let step = if name == "agent.cycle" {
                1
            } else {
                choices.len() - 1
            };
            let next = (index + step) % choices.len();
            if !choices
                .get(next)
                .is_some_and(|choice| catalog.mode_requires_approval(choice.id.as_str()))
            {
                if matches!(&*ui.route(), Route::Session { .. })
                    && let Some(choice) = choices.get(next)
                {
                    crate::selection_recovery::pick_agent(&ui, &catalog, choice.id.as_str());
                    return true;
                }
                return false;
            }
            if catalog.catalog_notice().is_some() {
                return false;
            }
            for distance in 2..=choices.len() {
                if let Some(choice) = choices.get((index + step * distance) % choices.len())
                    && !catalog.mode_requires_approval(choice.id.as_str())
                {
                    crate::selection_recovery::pick_agent(&ui, &catalog, choice.id.as_str());
                    break;
                }
            }
            true
        });
        commands = commands.command(crate::host_commands::replace(tui, action));
    }
    // The host's clear command copies the previous session model into
    // Home. Keep its navigation and tab policy without copying that choice.
    for (command, close) in [("session.new", false), ("session.clear", true)] {
        let window = tui.weak();
        let carry = choice.clone();
        let home = destination.clone();
        let action = Command::new(command, move |_| {
            if let Some(ui) = window.upgrade() {
                carry.agent.take();
                carry.started.take();
                if let Some(provider) = crate::host_commands::new_session(&ui, close, &home) {
                    carry.agent.replace(Some(CarriedAgent {
                        provider,
                        target: home.home_target(),
                    }));
                    apply_home_agent(&ui, &home, &carry);
                }
            }
        });
        commands = commands.command(crate::host_commands::replace(tui, action));
    }
    (
        leave,
        catalog,
        gate,
        tui.keymap.keymap().register_layer(commands),
    )
}
