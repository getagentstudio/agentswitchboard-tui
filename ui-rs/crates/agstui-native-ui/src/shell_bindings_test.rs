use super::{Arc, Route, Tui, observe_mounted_shell, pty_routes};
use std::collections::BTreeSet;

fn registered(tui: &Tui) -> BTreeSet<(String, String)> {
    use opentui::keymap::{CommandQuery, Visibility};
    let keymap = tui.keymap.keymap();
    let commands = keymap.commands(&CommandQuery::visibility(Visibility::Registered));
    let names = commands
        .iter()
        .map(|cmd| cmd.name.as_str())
        .collect::<Vec<_>>();
    let mut found = BTreeSet::new();
    for (id, bindings) in keymap.command_bindings(Visibility::Registered, &names) {
        for binding in bindings {
            let keys = binding
                .sequence
                .iter()
                .map(|part| part.stroke.to_string())
                .collect::<Vec<_>>()
                .join(" ");
            found.insert((id.clone(), keys));
        }
    }
    found
}

pub(super) fn assert_no_switchboard_shortcuts(tui: &Tui) {
    let extra = registered(tui)
        .into_iter()
        .filter(|(name, _)| name.starts_with("switchboard."))
        .collect::<Vec<_>>();
    assert!(extra.is_empty(), "{extra:?}");
}

#[test]
fn mounted_commands_add_no_key_sequences_to_pinned_opencode() {
    use opencode_local::cli_config::{Info, Resolved};
    use opencode_tui::{Args, Deps};
    observe_mounted_shell(|_, client| {
        let app = crate::shell_schedule::default_app();
        let http = adapter_api::client::Client::with_transport(
            "http://switchboard.invalid",
            Arc::new(pty_routes()),
        )
        .unwrap();
        let host = opencode_tui::app::mount_with(
            &app,
            Deps {
                client: http,
                directory: agstui_opencode_transport::UNREPORTED_FOLDER.into(),
                config: Resolved::new(Info::default(), |_| None),
                roots: None,
                route: Route::Home,
                continue_: false,
                events: true,
                builtins: vec![],
            },
            Args {
                no_plugins: true,
                flags: Some("-rich_media".into()),
                ..Default::default()
            },
        );
        for session in [false, true] {
            if session {
                host.show_session("ses_test".into());
                client.show_session("ses_test".into());
            }
            let upstream = registered(&host);
            let local = registered(client);
            assert!(!upstream.is_empty() && !local.is_empty());
            let extra = local
                .difference(&upstream)
                .filter(|(name, keys)| !(name == "session.undo" && keys == "ctrl+x u"))
                .collect::<Vec<_>>();
            assert!(extra.is_empty(), "{extra:?}");
        }
        host.plugins.deactivate_all();
        String::new()
    });
}
