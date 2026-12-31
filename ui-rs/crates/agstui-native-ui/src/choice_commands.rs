//! Bind the host's selection controls to explicit drafts. The stock Local
//! listener cannot distinguish a pick from a catalog or preference reload.
use agstui_opencode_transport::SwitchboardTransport;
use opencode_local::model_pref::{Model, cycle_variant};
use opencode_tui::{Route, Tui};
use opencode_tui_ui::{
    dialog::{DialogOptions, DialogSize},
    select::{self, SelectAction, SelectOption, SelectProps},
};
use opentui::keymap::{Command, Disposer, Layer};
use std::{rc::Rc, sync::Arc};

pub(super) fn install(
    ui: &Tui,
    source: Arc<SwitchboardTransport>,
    on_home_pick: Rc<dyn Fn()>,
) -> Disposer {
    // The loading layer replays picker commands once the first catalog is ready.
    let mut layer = Layer::new();
    for name in [
        "agent.list",
        "model.list",
        "variant.list",
        "variant.cycle",
        "model.cycle_recent",
        "model.cycle_recent_reverse",
        "model.cycle_favorite",
        "model.cycle_favorite_reverse",
    ] {
        let weak = ui.weak();
        let source = source.clone();
        let on_home_pick = on_home_pick.clone();
        let command = Command::new(name, move |_| {
            let Some(ui) = weak.upgrade() else {
                return false;
            };
            if !matches!(*ui.route(), Route::Home | Route::Session { .. }) {
                return false;
            }
            if let Some(id) = session(&ui.route()) {
                if let Some(reason) = source.send_block(id) {
                    crate::toast_notices::show_info(&ui, reason);
                    return true;
                }
                if matches!(name, "agent.list" | "model.list" | "variant.list") {
                    let notice = source.catalog_notice();
                    let owner = source.clone();
                    let id = id.to_owned();
                    ui.app.spawn(
                        async move { owner.load_focused_choices(&id).await },
                        |_, ()| {},
                    );
                    if let Some(reason) = notice {
                        crate::toast_notices::show_info(&ui, reason);
                        return true;
                    }
                }
            }
            match name {
                "agent.list" => {
                    if session(&ui.route()).is_none() {
                        let window = ui.weak();
                        ui.app.defer(move |_| {
                            if let Some(ui) = window.upgrade()
                                && matches!(*ui.route(), Route::Home)
                                && ui.dialogs.is_open()
                            {
                                crate::toast_notices::show_info(
                                    &ui,
                                    agstui_projection::router_reason_words::CODEX_START_NOTE,
                                );
                            }
                        });
                    }
                    modes(&ui, &source, on_home_pick.clone());
                }
                "model.list" => models(&ui, &source),
                "variant.list" => efforts(&ui, &source),
                "variant.cycle" => {
                    let variants = ui.local.variants();
                    if !variants.is_empty() {
                        let names = variants.iter().map(String::as_str).collect::<Vec<_>>();
                        let next =
                            cycle_variant(ui.local.variant().as_deref(), &names).or_else(|| {
                                (!names.contains(&"default"))
                                    .then(|| variants.first().cloned())
                                    .flatten()
                            });
                        pick_effort(&ui, &source, next.as_deref());
                    }
                }
                _ => cycle_model(
                    &ui,
                    &source,
                    name.contains("favorite"),
                    name.ends_with("reverse"),
                ),
            }
            true
        });
        layer = layer.command(crate::host_commands::replace(ui, command));
    }
    ui.keymap.keymap().register_layer(layer)
}

fn session(route: &Route) -> Option<&str> {
    match route {
        Route::Session { id } => Some(id.as_str()),
        _ => None,
    }
}

fn pick_effort(ui: &Tui, source: &SwitchboardTransport, value: Option<&str>) {
    let Some(model) = ui.local.current() else {
        return;
    };
    source.pick_effort(session(&ui.route()), &model.provider_id, value);
    ui.local.set_variant(value);
}

fn pick_model(ui: &Tui, source: &SwitchboardTransport, model: &Model, recent: bool) {
    let Some(info) = ui.local.model_info(model) else {
        return;
    };
    crate::prompt_reason::clear();
    source.pick_model(
        session(&ui.route()),
        &model.provider_id,
        &model.model_id,
        &info.name,
    );
    ui.local.set(model, recent);
}

fn cycle_model(ui: &Tui, source: &SwitchboardTransport, favorite: bool, reverse: bool) {
    let Some(current) = ui.local.current() else {
        return;
    };
    let mut choices = if favorite {
        ui.local.favorite()
    } else {
        ui.local.recent()
    };
    choices.retain(|m| m.provider_id == current.provider_id && ui.local.model_info(m).is_some());
    if reverse {
        choices.reverse();
    }
    if choices.is_empty() {
        if favorite {
            crate::toast_notices::show_error(ui, "Add a favorite model to use this shortcut");
        }
        return;
    }
    let next = choices
        .iter()
        .position(|m| *m == current)
        .map_or(0, |i| (i + 1) % choices.len());
    if let Some(model) = choices.get(next) {
        pick_model(ui, source, model, favorite);
    }
}

pub(crate) fn pick_agent(ui: &Tui, source: &SwitchboardTransport, label: &str) {
    if let Some(id) = session(&ui.route()) {
        source.pick_mode(id, label);
    }
    crate::prompt_reason::clear();
    ui.local.set_agent(label);
}

fn modes(ui: &Tui, source: &Arc<SwitchboardTransport>, on_home_pick: Rc<dyn Fn()>) {
    let route = ui.route();
    let weak = ui.weak();
    let source = source.clone();
    let rows: Vec<_> = ui
        .local
        .agents()
        .into_iter()
        .map(|agent| {
            let row = SelectOption::new(agent.id.0.clone(), agent.id.0);
            match agent.description {
                Some(description) => row.description(description),
                None => row,
            }
        })
        .collect();
    ui.dialogs.replace(
        move |cx| {
            let mut props = SelectProps::new("Select agent", rows.clone());
            props.search_in_title = true;
            props.title_placeholder = Some("Search agents".into());
            props.current = weak
                .upgrade()
                .and_then(|ui| ui.local.agent())
                .map(|a| a.id.0);
            let weak = weak.clone();
            let source = source.clone();
            let route = route.clone();
            let on_home_pick = on_home_pick.clone();
            props.on_select = Some(Rc::new(move |row| {
                let Some(ui) = weak.upgrade() else { return };
                if ui.route() == route
                    && ui.local.agents().iter().any(|a| a.id.as_str() == row.value)
                {
                    // set_agent notifies catalog listeners synchronously. Only a
                    // confirmed pick supersedes the carry, even for the same row.
                    if matches!(*route, Route::Home) {
                        on_home_pick();
                    }
                    pick_agent(&ui, &source, &row.value);
                } else {
                    crate::toast_notices::show_error(&ui, "The choices changed. Choose again.");
                }
                ui.dialogs.clear();
            }));
            select::select(cx, props).0
        },
        None,
        DialogOptions::default(),
    );
}

fn efforts(ui: &Tui, source: &Arc<SwitchboardTransport>) {
    let variants = ui.local.variants();
    if variants.is_empty() {
        crate::toast_notices::show_error(ui, "The current model does not support any variants.");
        return;
    }
    let mut rows = vec![SelectOption::new("Default", None)];
    rows.extend(
        variants
            .into_iter()
            .filter(|v| v != "default")
            .map(|v| SelectOption::new(v.clone(), Some(v))),
    );
    let weak = ui.weak();
    let route = ui.route();
    let model = ui.local.current();
    let source = source.clone();
    ui.dialogs.replace(
        move |cx| {
            let mut props = SelectProps::new("Select variant", rows.clone());
            props.flat = true;
            props.render_filter = false;
            let weak = weak.clone();
            let route = route.clone();
            let model = model.clone();
            let source = source.clone();
            props.current = weak.upgrade().map(|ui| ui.local.variant());
            props.on_select = Some(Rc::new(move |row| {
                let Some(ui) = weak.upgrade() else { return };
                ui.dialogs.clear();
                if ui.route() != route
                    || ui.local.current() != model
                    || row
                        .value
                        .as_ref()
                        .is_some_and(|v| !ui.local.variants().contains(v))
                {
                    crate::toast_notices::show_error(&ui, "The choices changed. Choose again.");
                    return;
                }
                pick_effort(&ui, &source, row.value.as_deref());
            }));
            select::select(cx, props).0
        },
        None,
        DialogOptions::default(),
    );
}

fn models(ui: &Tui, source: &Arc<SwitchboardTransport>) {
    let Some(current) = ui.local.current() else {
        crate::toast_notices::show_error(ui, "The agent is not known yet.");
        return;
    };
    let weak = ui.weak();
    let route = ui.route();
    let source = source.clone();
    ui.dialogs.replace(
        move |cx| {
            let window = weak.clone();
            let provider = current.provider_id.clone();
            let search = Rc::new(std::cell::RefCell::new(String::new()));
            let typed = search.clone();
            let mut props = SelectProps::dynamic(
                "Select model",
                Rc::new(move |query| {
                    let Some(ui) = window.upgrade() else {
                        return Vec::new();
                    };
                    typed.replace(query.to_owned());
                    opencode_tui::dialogs::model::options(&ui.local, query)
                        .into_iter()
                        .filter(|row| {
                            row.value.provider_id == provider && !row.value.model_id.is_empty()
                        })
                        .collect()
                }),
            );
            props.current = Some(current.clone());
            props.flat = true;
            props.skip_filter = true;
            props.search_in_title = true;
            props.title_placeholder = Some("Search models".into());
            let window = weak.clone();
            props.actions = vec![SelectAction::new(
                "model.dialog.favorite",
                "Favorite",
                move |row: &SelectOption<Model>| {
                    if let Some(ui) = window.upgrade() {
                        ui.local.toggle_favorite(&row.value);
                    }
                },
            )];
            let weak = weak.clone();
            let route = route.clone();
            let source = source.clone();
            props.on_select = Some(Rc::new(move |row| {
                let Some(ui) = weak.upgrade() else { return };
                if ui.route() != route
                    || ui.local.model_info(&row.value).is_none()
                    || ui
                        .local
                        .current()
                        .is_none_or(|m| m.provider_id != row.value.provider_id)
                {
                    ui.dialogs.clear();
                    crate::toast_notices::show_error(&ui, "The choices changed. Choose again.");
                    return;
                }
                pick_model(&ui, &source, &row.value, true);
                // The host's multiword search matches a named variant along
                // with the model. The public option carries just the model ID.
                let variants = ui.local.variants();
                let query = search.borrow();
                let named = query.split_whitespace().find_map(|word| {
                    variants
                        .iter()
                        .find(|variant| variant.eq_ignore_ascii_case(word))
                });
                if let Some(variant) = named
                    && query.split_whitespace().nth(1).is_some()
                {
                    pick_effort(&ui, &source, Some(variant));
                    ui.dialogs.clear();
                } else if ui.local.variant().is_none() && !variants.is_empty() {
                    efforts(&ui, &source);
                } else {
                    ui.dialogs.clear();
                }
            }));
            select::select(cx, props).0
        },
        None,
        DialogOptions::new(DialogSize::Large),
    );
}
