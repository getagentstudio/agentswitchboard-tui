use opencode_local::cli_config::{self, Info, Keybinds, Plugin};
use std::path::PathBuf;

pub(super) fn config_path(home: Option<PathBuf>) -> Option<PathBuf> {
    home.filter(|p| p.is_absolute())
        .map(|p| p.join(".config/agstui/cli.json"))
}

fn default_info() -> Info {
    cli_config::merge(&[Some(serde_json::json!({
        "scroll":{"speed":3.5,"acceleration":true},
        "session":{"scrollbar":true,"submit_scroll":"keep","verbosity":"low","grouping":"auto","thinking":"show","markdown":"rendered"},
        "terminal":{"copy":"select"},"mouse":true,"animations":true,
        "tabs":{"layout":"horizontal","indicators":"status"},
        "theme":{"name":"cursor","mode":"dark"}
    }))])
}

fn resolve(text: Option<&str>) -> (Info, Option<&'static str>) {
    let defaults = default_info();
    let (mut info, warning) = match text {
        None => (defaults, None),
        Some(text) => match cli_config::decode_text(text) {
            Some(mut user) => {
                // Only display preferences cross the boundary. In particular, never auto-accept.
                if let Some(session) = &mut user.session {
                    session.permissions = None;
                    session.new_location = None;
                }
                let preferences = Info {
                    scroll: user.scroll,
                    session: user.session,
                    terminal: user.terminal,
                    mouse: user.mouse,
                    animations: user.animations,
                    tabs: user.tabs,
                    theme: user.theme,
                    ..Info::default()
                };
                (
                    cli_config::merge(&[Some(defaults.to_value()), Some(preferences.to_value())]),
                    None,
                )
            }
            None => (
                defaults,
                Some("Ignored invalid ~/.config/agstui/cli.json. Using defaults."),
            ),
        },
    };
    info.keybinds = Some(Keybinds(
        [("model.dialog.provider".into(), false.into())]
            .into_iter()
            .collect(),
    ));
    info.plugins = Some(vec![
        Plugin::Name("-opencode.home.footer".into()),
        Plugin::Name("-opencode.btw".into()),
    ]);
    info.experimental = Some(
        [
            ("terminal-results".into(), true),
            ("client-mcp".into(), false),
        ]
        .into_iter()
        .collect(),
    );
    (info, warning)
}

pub(super) fn load(path: Option<PathBuf>) -> (Info, Option<&'static str>) {
    let bytes = path.and_then(|path| std::fs::read(path).ok());
    resolve(
        bytes
            .as_deref()
            .map(|bytes| std::str::from_utf8(bytes).unwrap_or_default()),
    )
}

#[cfg(test)]
#[path = "agstui_config_test.rs"]
mod tests;
