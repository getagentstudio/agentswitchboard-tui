use crate::{
    PluginHandle, ScreenSnapshot,
    dialog_layout::{Cursor, Grid, NAVIGATION, close, key_name, layer, register_dialog},
    plugin_state::PluginAction,
};
use agstui_driving_core::SessionListViewState;
use agstui_projection::SanitizedText;
use opencode_plugin_abi::{
    Setup,
    interact::{Event, Handled, LayerScope},
    v2::{Node, Place, Surface},
};
use std::{cell::RefCell, rc::Rc};

pub const NAME: &str = "switchboard.sessions";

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
        .filter(|label| !label.is_empty())
        .unwrap_or_else(|| short_id(&session.machine_id));
    let state = match session.session_state.as_deref() {
        Some(state @ ("active" | "ended" | "detached")) => format!(" · {state}"),
        _ => String::new(),
    };
    format!("{title}{badge}  {machine}{state}")
}

#[derive(Default)]
struct Picker {
    cursor: Cursor,
    generation: Option<u64>,
}

impl Picker {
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
                self.cursor.position = sessions
                    .iter()
                    .position(|session| session.session_id == active.target.session_id)
                    .unwrap_or_default();
            }
        }
    }

    fn render(&mut self, screen: &ScreenSnapshot, grid: Grid<'_>) -> Node {
        let mut rows = vec![grid.row("heading", "Sessions  F6", true)];
        match &screen.sessions {
            SessionListViewState::Idle => {
                rows.push(grid.row("idle", "Session list not loaded", false))
            }
            SessionListViewState::Loading { .. } => {
                rows.push(grid.row("loading", "Loading sessions...", false))
            }
            SessionListViewState::Error { message, .. } => {
                let message = agstui_projection::SanitizedText::sanitize(message);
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
                    let label = match workspace_filter_applied {
                        Some(false) => "Workspace not applied",
                        Some(true) => "Workspace",
                        None => "Workspace requested",
                    };
                    rows.push(grid.row(
                        "workspace",
                        &format!(
                            "{label}: {}",
                            screen.filters.workspace_id.as_deref().unwrap_or("scoped")
                        ),
                        false,
                    ));
                }
                if sessions.is_empty() {
                    rows.push(grid.row("empty", "No sessions", false));
                }
                let room = grid.rows.saturating_sub(rows.len() + 1);
                for index in self.cursor.window(room, sessions.len()) {
                    if let Some(session) = sessions.get(index) {
                        let active = self.cursor.position == index;
                        let marker = if active { ">" } else { " " };
                        let name = session_row(session);
                        rows.push(grid.row(
                            format!("session-{generation}-{index}"),
                            &format!("{marker} {name}"),
                            active,
                        ));
                    }
                }
            }
        }
        rows.push(grid.row(
            "keys",
            match screen.sessions {
                SessionListViewState::Error { .. } | SessionListViewState::Idle => {
                    "[r] Refresh · Esc close"
                }
                SessionListViewState::Loading { .. } => "Esc close",
                SessionListViewState::Loaded { .. } => "Enter switch · Esc close",
            },
            false,
        ));
        Node::column(rows).with_id(NAME)
    }

    fn selected(&self, screen: &ScreenSnapshot) -> Option<PluginAction> {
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
        sessions
            .get(self.cursor.position)
            .cloned()
            .map(PluginAction::Focus)
    }
}

pub fn register(setup: &mut Setup<'_>, handle: PluginHandle) {
    register_dialog(setup, NAME, "Switch session");
    let picker = Rc::new(RefCell::new(Picker::default()));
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
            &[NAVIGATION, &["enter", "r"]].concat(),
        )])
        .on(move |host, event| {
            if let Event::Mount { mounted: true, .. } = event {
                picker
                    .borrow_mut()
                    .select_focused(&handle.state().snapshot());
                return Handled::Pass;
            }
            let Some(key) = key_name(event) else {
                return Handled::Pass;
            };
            match key {
                "r" if matches!(
                    handle.state().snapshot().sessions,
                    SessionListViewState::Idle | SessionListViewState::Error { .. }
                ) =>
                {
                    handle.state().send(PluginAction::RefreshSessions)
                }
                "enter" => {
                    let action = picker.borrow().selected(&handle.state().snapshot());
                    if let Some(action) = action {
                        handle.state().send(action);
                        close(host, NAME);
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
