use crate::{
    PluginHandle, ScreenSnapshot,
    dialog_layout::{Cursor, Grid, NAVIGATION, close, key_name, layer, register_dialog},
    plugin_state::PluginAction,
};
use agstui_driving_core::SessionListViewState;
use agstui_projection::SanitizedText;
use opencode_plugin_abi::{
    Click, Command, Setup, Toast, Variant,
    interact::{Event, Handled, LayerScope},
    v2::{Node, Place, Surface},
};
use std::{cell::RefCell, rc::Rc};

pub const NAME: &str = "switchboard.sessions";
const OPEN_ROW: &str = "switchboard.open_row";

fn display_text(raw: &str) -> String {
    SanitizedText::sanitize(raw)
        .as_str()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn session_row(session: &agentstudio_gateway_contract::session_list_wire::ListedSession) -> String {
    let short_id = |raw: &str| SanitizedText::short_id(raw).unwrap_or_default();
    let mut title = display_text(&session.title);
    if title.is_empty() {
        title = short_id(&session.session_id);
    }
    let badge = session
        .endpoint
        .as_ref()
        .map(|endpoint| match endpoint.endpoint_id.as_str() {
            "claude-local" => "claude".into(),
            "codex-local" => "codex".into(),
            "antigravity-local" => "agy".into(),
            "cursor-local" => "cursor".into(),
            other => display_text(other),
        })
        .filter(|name| !name.is_empty())
        .map(|name| format!("  [{name}]"))
        .unwrap_or_default();
    let machine = session
        .machine_label
        .as_deref()
        .map(display_text)
        .map(|label| {
            if label == "this-mac" {
                "this Mac".into()
            } else {
                label
            }
        })
        .filter(|label| !label.is_empty())
        .unwrap_or_else(|| short_id(&session.machine_id));
    let state = match session.session_state.as_deref() {
        Some(state @ ("active" | "detached")) => format!(" · {state}"),
        _ => String::new(),
    };
    format!("{title}{badge}  {machine}{state}")
}

#[derive(Default)]
struct Picker {
    show_archived: bool,
    cursor: Cursor,
    generation: Option<u64>,
    painted: Vec<agentstudio_gateway_contract::session_list_wire::ListedSession>,
}

impl Picker {
    fn visible<'a>(
        &self,
        sessions: &'a [agentstudio_gateway_contract::session_list_wire::ListedSession],
    ) -> impl Iterator<Item = &'a agentstudio_gateway_contract::session_list_wire::ListedSession> + use<'a>
    {
        let show = self.show_archived;
        sessions
            .iter()
            .filter(move |s| show || s.session_state.as_deref() != Some("ended"))
    }

    fn select_focused(&mut self, screen: &ScreenSnapshot) {
        self.cursor.position = 0;
        self.generation = None;
        if let SessionListViewState::Loaded {
            sessions,
            generation,
            ..
        } = &screen.sessions
        {
            self.generation = Some(*generation);
            if let Some(active) = &screen.active {
                self.cursor.position = self
                    .visible(sessions)
                    .position(|session| {
                        session.session_id == active.target.session_id
                            && session.endpoint.as_ref() == Some(&active.target.endpoint)
                    })
                    .unwrap_or_default();
            }
        }
    }

    fn render(&mut self, screen: &ScreenSnapshot, grid: Grid<'_>) -> Node {
        let mut rows = vec![grid.row("heading", "Sessions", true)];
        let mut keys = "Enter switch · Esc close".to_owned();
        let mut archived_toggle = false;
        match &screen.sessions {
            SessionListViewState::Idle => {
                rows.push(grid.row("idle", "Session list not loaded", false))
            }
            SessionListViewState::Loading { .. } => {
                rows.push(grid.row("loading", "Loading sessions...", false))
            }
            SessionListViewState::Error { message, .. } => {
                let message = agstui_projection::router_reason_words::request_reason(message);
                let reason = if message.as_str().trim().is_empty() {
                    "Refresh failed"
                } else {
                    message.as_str()
                };
                rows.push(grid.row("error", "Sessions unavailable:", true));
                rows.push(grid.row("reason", reason.trim(), false));
            }
            SessionListViewState::Loaded {
                sessions,
                partial,
                generation,
                workspace_filter_applied,
            } => {
                if self.generation != Some(*generation) {
                    self.select_focused(screen);
                }
                if *partial {
                    for (index, line) in grid
                        .wrap("Partial list — more sessions may exist")
                        .iter()
                        .enumerate()
                    {
                        rows.push(grid.row(format!("partial-{index}"), line, true));
                    }
                }
                if let Some(machine) = &screen.machine_filter {
                    rows.push(grid.row("machine", &format!("Machine: {machine}"), false));
                }
                if let Some(filter) = &screen.filters.title_filter {
                    rows.push(grid.row("title", &format!("Title: {}", filter.as_str()), false));
                }
                if *workspace_filter_applied == Some(true) || screen.filters.workspace_id.is_some()
                {
                    let workspace = screen.filters.workspace_id.as_deref().map_or_else(
                        || "Workspace: scoped".to_owned(),
                        |id| {
                            crate::folder_dialog::workspace_label(
                                id,
                                screen.workspace_name.as_deref(),
                            )
                        },
                    );
                    let label = match workspace_filter_applied {
                        Some(false) => format!("Workspace not applied: {workspace}"),
                        Some(true) => workspace,
                        None => format!("Workspace requested: {workspace}"),
                    };
                    rows.push(grid.row("workspace", &label, false));
                }
                let archived = sessions
                    .iter()
                    .filter(|s| s.session_state.as_deref() == Some("ended"))
                    .count();
                archived_toggle = self.show_archived || archived != 0;
                if self.show_archived {
                    keys = "Hide archived · Enter · Esc".into();
                } else if archived != 0 {
                    keys = format!("Show archived ({archived}) · Enter · Esc");
                }
                let sessions = self.visible(sessions).collect::<Vec<_>>();
                self.painted = sessions.iter().copied().cloned().collect();
                if sessions.is_empty() {
                    rows.push(grid.row("empty", "No sessions", false));
                }
                let room = grid.rows.saturating_sub(rows.len() + 1);
                for index in self.cursor.window(room, sessions.len()) {
                    if let Some(session) = sessions.get(index) {
                        let active = self.cursor.position == index;
                        let marker = if active { ">" } else { " " };
                        let name = session_row(session);
                        let label = crate::plugin_state::tab_mark(&screen.background, session)
                            .map_or("", |m| m.label());
                        let activity = format!(" · {label}");
                        let suffix = if !label.is_empty() {
                            activity.as_str()
                        } else if session.session_state.as_deref() == Some("ended") {
                            " · ended"
                        } else {
                            ""
                        };
                        rows.push(
                            grid.row_with_suffix(
                                format!("session-{generation}-{index}"),
                                &format!("{marker} {name}"),
                                suffix,
                                active,
                            )
                            .on_click(
                                Click::command(OPEN_ROW)
                                    .input(format!("{generation}:{}:{index}", self.show_archived)),
                            ),
                        );
                    }
                }
            }
        }
        let footer = grid.row(
            "keys-text",
            match screen.sessions {
                SessionListViewState::Error { .. } | SessionListViewState::Idle => {
                    "Refresh · Esc close"
                }
                SessionListViewState::Loading { .. } => "Esc close",
                SessionListViewState::Loaded { .. } => &keys,
            },
            false,
        );
        rows.push(match screen.sessions {
            SessionListViewState::Idle | SessionListViewState::Error { .. } => {
                crate::dialog_layout::tappable("refresh-list", footer)
            }
            SessionListViewState::Loaded { .. } if archived_toggle => {
                crate::dialog_layout::tappable("toggle-archived", footer)
            }
            _ => footer,
        });
        Node::column(rows).with_id(NAME)
    }

    fn selected(&self, screen: &ScreenSnapshot, index: usize) -> Option<PluginAction> {
        let SessionListViewState::Loaded {
            sessions,
            generation,
            ..
        } = &screen.sessions
        else {
            return None;
        };
        if Some(*generation) != self.generation {
            return None;
        }
        // An activity answer may reorder the list between painting and Enter.
        let painted = self.painted.get(index)?;
        self.visible(sessions)
            .find(|row| *row == painted)
            .cloned()
            .map(PluginAction::Focus)
    }
}

pub fn register(setup: &mut Setup<'_>, handle: PluginHandle) {
    register_dialog(setup, NAME, "Chats");
    let picker = Rc::new(RefCell::new(Picker::default()));
    let clicked = picker.clone();
    let controls = handle.clone();
    setup.command(Command::new(OPEN_ROW), move |host, input| {
        let stale = || {
            host.toast(Toast::new(
                Variant::Info,
                "The session list changed. Choose again.",
            ));
            Handled::Consume
        };
        let picker = clicked.borrow();
        let Some(generation) = picker.generation else {
            return stale();
        };
        let prefix = format!("{generation}:{}:", picker.show_archived);
        let Some(index) = input
            .and_then(|s| s.strip_prefix(&prefix))
            .and_then(|s| s.parse().ok())
        else {
            return stale();
        };
        let Some(action) = picker.selected(&controls.state().snapshot(), index) else {
            return stale();
        };
        drop(picker);
        controls.state().send(action);
        close(host, NAME);
        Handled::Consume
    });
    let view_picker = picker.clone();
    let source = handle.clone();
    setup.surface(
        Surface::new(NAME, Place::Dialog(NAME.into()), move |view| {
            view_picker
                .borrow_mut()
                .render(&source.state().snapshot(), Grid::dialog(view))
        })
        .mounts()
        .layers(vec![layer(
            LayerScope::Surface,
            &[NAVIGATION, &["enter"]].concat(),
        )])
        .on(move |host, event| {
            if let Event::Mount { mounted: true, .. } = event {
                picker.borrow_mut().show_archived = false;
                picker
                    .borrow_mut()
                    .select_focused(&handle.state().snapshot());
                return Handled::Pass;
            }
            let Some(key) = crate::dialog_layout::tapped(event).or_else(|| key_name(event)) else {
                return Handled::Pass;
            };
            match key {
                "toggle-archived" => {
                    let mut picker = picker.borrow_mut();
                    picker.show_archived = !picker.show_archived;
                    picker.select_focused(&handle.state().snapshot());
                }
                "refresh-list"
                    if matches!(
                        handle.state().snapshot().sessions,
                        SessionListViewState::Idle | SessionListViewState::Error { .. }
                    ) =>
                {
                    handle.state().send(PluginAction::RefreshSessions)
                }
                "enter" => {
                    let action = picker
                        .borrow()
                        .selected(&handle.state().snapshot(), picker.borrow().cursor.position);
                    if let Some(action) = action {
                        handle.state().send(action);
                        return crate::dialog_layout::close_on_input(host, NAME, event);
                    } else if !picker.borrow().painted.is_empty() {
                        host.toast(Toast::new(
                            Variant::Info,
                            "The session list changed. Choose again.",
                        ));
                    }
                }
                _ if picker.borrow_mut().cursor.navigate(key) => {}
                _ => return Handled::Pass,
            }
            Handled::Consume
        }),
    );
}

#[cfg(test)]
#[path = "session_picker_surface_test.rs"]
mod tests;
