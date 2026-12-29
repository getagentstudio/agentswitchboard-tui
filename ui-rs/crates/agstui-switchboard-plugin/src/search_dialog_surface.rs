use crate::{
    PluginAction, PluginHandle, SwitchboardPluginState,
    dialog_layout::{Cursor, Grid, close_on_input, key_name, layer, register_dialog},
    driving_status_surface::LATEST,
    plugin_state::SearchState,
};
use agentstudio_gateway_contract::session_read_wire::{
    SEARCH_HIT_LIMIT, SEARCH_OPEN_MESSAGE_LIMIT, SearchArguments, SearchHit, SearchReply,
    SearchScope, SearchWords,
};
use opencode_plugin_abi::{
    Setup,
    interact::{Event, Handled, LayerScope},
    v2::{Node, Place, Surface},
};
use std::{cell::RefCell, rc::Rc};

pub const NAME: &str = "switchboard.search";

/// Why this hit cannot open in the transcript, which loads from the newest message down to
/// it. A hit whose depth the search did not say is left to the gateway.
fn too_deep(hit: &SearchHit) -> Option<String> {
    hit.depth_at_cut
        .filter(|depth| *depth > SEARCH_OPEN_MESSAGE_LIMIT)
        .map(|_| {
            format!(
                "Too deep for the live transcript: over {SEARCH_OPEN_MESSAGE_LIMIT} messages back. \
                 Enter opens the part around it"
            )
        })
}

fn render(state: &SwitchboardPluginState, cursor: &mut Cursor, grid: Grid<'_>) -> Node {
    let grid = Grid {
        width: grid.width.saturating_sub(2),
        rows: grid.rows.saturating_sub(2),
        ..grid
    };
    let latest = state.snapshot().active.is_some_and(|a| a.newer_trimmed);
    let ui = state.interaction();
    let mut rows = vec![
        grid.row("heading", "Search sessions", true),
        Node::input(&ui.query).with_id("query"),
    ];
    match &ui.search {
        SearchState::Idle => rows.push(grid.row("idle", "Type what you look for.", false)),
        SearchState::Loading { .. } => rows.push(grid.row("loading", "Searching...", false)),
        SearchState::Error(reason) => {
            rows.push(grid.row("error", &format!("Error: {reason}"), true))
        }
        SearchState::Ready(SearchReply::Ok { hits, truncated }) => {
            if hits.is_empty() {
                rows.push(grid.row("empty", "No matches", false));
            }
            if *truncated {
                rows.push(grid.row("limited", "More matches exist", true));
            }
            let selected = cursor.position.min(hits.len().saturating_sub(1));
            let refusal = hits.get(selected).and_then(too_deep);
            let refusal = refusal.map_or_else(Vec::new, |reason| grid.wrap(&reason));
            let room = grid
                .rows
                .saturating_sub(rows.len() + 2 + usize::from(latest) + refusal.len());
            for index in cursor.window(room, hits.len()) {
                if let Some(hit) = hits.get(index) {
                    let selected = cursor.position == index;
                    let mark = if selected { ">" } else { " " };
                    let text = hit.snippet.as_deref().unwrap_or(&hit.target.session_id);
                    rows.push(grid.row(
                        format!("hit-{index}"),
                        &format!("{mark} {text}"),
                        selected,
                    ));
                }
            }
            if !hits.is_empty() && refusal.is_empty() {
                rows.push(crate::dialog_layout::tappable(
                    "through-hit",
                    grid.row("through-label", "Open through latest", true),
                ));
            }
            for (index, line) in refusal.iter().enumerate() {
                rows.push(grid.row(format!("too-deep-{index}"), line, true));
            }
        }
    }
    if latest {
        rows.push(crate::dialog_layout::tappable(
            "reload-tail",
            grid.row("latest", "Reload live tail", true),
        ));
    }
    let keys = if matches!(ui.search, SearchState::Idle) {
        "Enter to search · Esc close"
    } else {
        "Enter open · Esc close"
    };
    rows.push(grid.row("keys", keys, false));
    let mut body = Node::column(rows).with_id(NAME);
    if let Node::Box { border, .. } = &mut body {
        *border = Some(Box::new(opencode_plugin_abi::Border::new()));
    }
    body
}

fn submit(state: &SwitchboardPluginState, index: usize, through: bool) -> bool {
    let active = state.snapshot().active;
    let mut ui = state.interaction();
    if let SearchState::Ready(SearchReply::Ok { hits, .. }) = &ui.search
        && let Some(hit) = hits.get(index)
    {
        if through && too_deep(hit).is_some() {
            return false;
        }
        let target = hit.target.clone();
        let hit = hit.hit.clone();
        drop(ui);
        state.send(if through {
            PluginAction::NewestThroughHit { target, hit }
        } else {
            PluginAction::Around { target, hit }
        });
        return true;
    }
    if through || ui.query.trim().is_empty() || matches!(ui.search, SearchState::Loading { .. }) {
        return false;
    }
    let Some(active) = active else {
        ui.search = SearchState::Error("No focused session".into());
        return false;
    };
    let Ok(words) = SearchWords::try_from(ui.query.clone()) else {
        ui.search = SearchState::Error("Try a shorter search.".into());
        return false;
    };
    let arguments = SearchArguments {
        scope: SearchScope::Workspace {
            endpoint: active.target.endpoint,
        },
        words,
        limit: SEARCH_HIT_LIMIT,
    };
    ui.generation = ui.generation.wrapping_add(1);
    let generation = ui.generation;
    ui.search = SearchState::Loading { generation };
    drop(ui);
    state.send(PluginAction::Search {
        generation,
        arguments,
    });
    false
}

pub fn register(setup: &mut Setup<'_>, handle: PluginHandle) {
    register_dialog(setup, NAME, "Search sessions");
    let cursor = Rc::new(RefCell::new(Cursor::default()));
    let view_cursor = cursor.clone();
    let source = handle.clone();
    setup.surface(
        Surface::new(NAME, Place::Dialog(NAME.into()), move |view| {
            render(
                source.state(),
                &mut view_cursor.borrow_mut(),
                Grid::dialog(view),
            )
        })
        .mounts()
        .layers(vec![{
            let mut keys = layer(LayerScope::Surface, &["up", "down", "enter", "tab"]);
            keys.any = true;
            keys.paste = true;
            keys
        }])
        .on(move |host, event| {
            let state = handle.state();
            // A shortcut from the composer can move focus after Mount, cancelling
            // the host's pending focus. Keep that first input in this surface.
            let input = match event {
                Event::Change { node, text, .. } | Event::Submit { node, text, .. }
                    if node == "query" =>
                {
                    Some(text.clone())
                }
                Event::Key(k)
                    if k.key == "backspace" && host.focused().node.as_deref() != Some("query") =>
                {
                    let mut query = state.interaction().query.clone();
                    query.pop();
                    host.focus("query");
                    Some(query)
                }
                _ if host.focused().node.as_deref() != Some("query") => {
                    crate::approval_visibility::printable(event).map(|text| {
                        let mut query = state.interaction().query.clone();
                        query.push_str(&text);
                        host.focus("query");
                        query
                    })
                }
                _ => None,
            };
            if let Some(text) = input {
                let mut ui = state.interaction();
                let query = agstui_projection::SanitizedText::sanitize(&text)
                    .as_str()
                    .replace(['\n', '\t'], " ");
                if ui.query != query {
                    ui.query = query;
                    let searching = matches!(ui.search, SearchState::Loading { .. });
                    ui.search = SearchState::Idle;
                    cursor.borrow_mut().position = 0;
                    drop(ui);
                    if searching {
                        state.send(PluginAction::CancelSearch);
                    }
                }
                if !matches!(event, Event::Submit { .. }) {
                    return Handled::Consume;
                }
            }
            if crate::dialog_layout::tapped(event) == Some("reload-tail") {
                host.dispatch(LATEST, None);
                return close_on_input(host, NAME, event);
            }
            if crate::dialog_layout::tapped(event) == Some("through-hit") {
                if submit(state, cursor.borrow().position, true) {
                    return close_on_input(host, NAME, event);
                }
                return Handled::Consume;
            }
            let key = match event {
                Event::Closed { .. } => {
                    let mut ui = state.interaction();
                    if matches!(ui.search, SearchState::Loading { .. }) {
                        ui.search = SearchState::Idle;
                        drop(ui);
                        state.send(PluginAction::CancelSearch);
                    }
                    return Handled::Pass;
                }
                Event::Mount { mounted: true, .. } => {
                    host.focus("query");
                    return Handled::Pass;
                }
                Event::Submit { node, .. } if node == "query" => "enter",
                _ => match key_name(event) {
                    Some(key) => key,
                    None => return Handled::Pass,
                },
            };
            match key {
                "enter" => {
                    if submit(state, cursor.borrow().position, false) {
                        return close_on_input(host, NAME, event);
                    }
                }
                "tab" => host.focus("query"),
                "j" | "k" | "home" | "end" | "backspace" => return Handled::Pass,
                _ if cursor.borrow_mut().navigate(key) => {}
                _ => return Handled::Pass,
            }
            Handled::Consume
        }),
    );
}

#[cfg(test)]
#[path = "search_dialog_surface_test.rs"]
mod tests;
