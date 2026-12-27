//! Home uses the existing prompt and list dialogs. The transport owns the
//! selected workspace and folder, including the choices made in another tab.
use crate::PluginHandle;
use agstui_projection::SanitizedText;
use opencode_plugin_abi::{
    Command, Fetch, Prompt, Route, Select, SelectOption, Setup, Toast, Variant,
    interact::{Handled, LayerScope},
    task::Cx,
    types::V2Event,
};
const NAME: &str = "switchboard.folder";
const PATH: &str = "/api/switchboard/folder";
async fn choose(cx: &Cx) -> Result<bool, String> {
    let mut choices = cx.fetch(Fetch::new("GET", PATH)).await?;
    let workspaces = choices
        .get("workspaces")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "Choose a workspace.".to_owned())?;
    let workspace = if workspaces.len() > 1 {
        let options = workspaces
            .iter()
            .filter_map(|w| w.as_str())
            .map(|id| SelectOption::new(id, id))
            .collect();
        let Some(id) = cx.select(Select::ask("Workspace", options)).await else {
            return Ok(false);
        };
        let mut req = Fetch::new("POST", PATH);
        req.body = Some([("workspace", id.clone())].into_iter().collect());
        choices = cx.fetch(req).await?;
        id
    } else {
        choices
            .get("workspace")
            .and_then(|w| w.as_str())
            .ok_or_else(|| "Choose a workspace.".to_owned())?
            .to_owned()
    };
    let mut rows = choices
        .get("folders")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|f| f.as_str())
        .map(|f| SelectOption::new(SanitizedText::sanitize(f).as_str(), f))
        .collect::<Vec<_>>();
    rows.push(SelectOption::new("Type a folder", ""));
    let Some(mut folder) = cx.select(Select::ask("Folder", rows)).await else {
        return Ok(false);
    };
    if folder.is_empty() {
        let Some(path) = cx.prompt(Prompt::ask("Folder")).await else {
            return Ok(false);
        };
        folder = path;
    }
    let mut req = Fetch::new("POST", PATH);
    req.body = Some(
        [("workspace", workspace), ("folder", folder)]
            .into_iter()
            .collect(),
    );
    cx.fetch(req).await?;
    Ok(true)
}
pub(super) fn register(setup: &mut Setup<'_>, handle: PluginHandle) {
    let mut guard = crate::dialog_layout::layer(LayerScope::Global, &[]);
    for command in [
        "model.list",
        "agent.list",
        "agent.cycle",
        "agent.cycle.reverse",
        "variant.list",
        "variant.cycle",
        "prompt.skills",
    ] {
        guard
            .keys
            .push(opencode_plugin_abi::interact::Bind::command(
                command, command,
            ));
    }
    let catalog = handle.clone();
    setup.layer(guard, move |host, _| {
        if let Route::Session { id } = host.route()
            && let Some(message) = catalog
                .state()
                .snapshot()
                .active
                .filter(|session| session.target.session_id == id)
                .and_then(|session| session.catalog_notice)
        {
            host.toast(Toast::new(Variant::Info, message));
            return Handled::Consume;
        }
        Handled::Pass
    });
    let resume = setup.tasks();
    setup.command(Command::new("switchboard.start.choose"), move |host, _| {
        if !matches!(host.route(), Route::Home) {
            return Handled::Pass;
        }
        resume.spawn(host, |cx| async move {
            match choose(&cx).await {
                Ok(true) => cx.with(|host| {
                    if matches!(host.route(), Route::Home) {
                        host.dispatch("prompt.submit", None);
                    }
                }),
                Ok(false) => {}
                Err(message) => cx.with(|host| {
                    host.toast(Toast::new(
                        Variant::Error,
                        SanitizedText::sanitize(&message).as_str(),
                    ))
                }),
            }
        });
        Handled::Consume
    });
    let tasks = setup.tasks();
    setup.command(
        Command::new(NAME)
            .title("Choose folder (F5)")
            .palette()
            .slash("folder"),
        move |host, _| {
            if !matches!(host.route(), Route::Home) {
                return Handled::Pass;
            }
            handle.state().begin_action();
            tasks.spawn(host, |cx| async move {
                if let Err(message) = choose(&cx).await {
                    cx.with(|host| {
                        host.toast(Toast::new(
                            Variant::Error,
                            SanitizedText::sanitize(&message).as_str(),
                        ))
                    });
                }
            });
            Handled::Consume
        },
    );
    setup.layer(
        crate::dialog_layout::layer(LayerScope::Global, &["f5"]),
        |host, _| {
            if matches!(host.route(), Route::Home) {
                host.dispatch(NAME, None);
                Handled::Consume
            } else {
                Handled::Pass
            }
        },
    );
    setup.on_event(&["switchboard.start.ready"], |host, event| {
        if let V2Event::Unknown(data) = event
            && let Some(alias) = data.pointer("/data/alias").and_then(|v| v.as_str())
            && let Some(real) = data.pointer("/data/sessionID").and_then(|v| v.as_str())
            && matches!(host.route(),Route::Session{id} if id==alias)
        {
            host.navigate(Route::Session { id: real.into() });
        }
    });
}
