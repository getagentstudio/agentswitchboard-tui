use opencode_tui::Tui;
use opentui::keymap::{CommandQuery, Visibility};
use std::rc::Rc;

// Active contains the host declarations even when a desktop layer hides them.
// Registered plugin-only additions need no exception. The shell intentionally
// disables built-in /btw (including the former fork alias) and the stock Home footer
// before mount. No mounted host command may disappear.
pub(super) fn check_commands(ui: &Tui) {
    let engine = ui.keymap.keymap();
    let active = engine.commands(&CommandQuery::visibility(Visibility::Active));
    let visible = engine.commands(&CommandQuery::default());
    let views = ui.keymap.commands();
    let mut missing = Vec::new();
    let overrides = [
        "model.list",
        "agent.list",
        "variant.list",
        "session.new",
        "session.clear",
        "session.copy.id",
        "prompt.submit",
        "prompt.queue",
        "prompt.skills",
        "variant.cycle",
    ];
    for host in active.iter().filter(|cmd| cmd.data.is_some()) {
        let Some(current) = visible.iter().find(|cmd| cmd.name == host.name) else {
            panic!("missing {}", host.name)
        };
        if current.data.is_none()
            // Plugin Bind::command adds a second, untitled dispatch hook.
            // Compare the titled host declaration, including its slash data.
            || (host.title.is_some() && overrides.contains(&host.name.as_str())
                && !Rc::ptr_eq(host.data.as_ref().unwrap(), current.data.as_ref().unwrap()))
        {
            missing.push(host.name.clone());
        }
    }
    assert!(
        missing.is_empty(),
        "lost host declarations (including palette/slash): {missing:?}"
    );
    for (id, title, slash) in [
        ("session.new", "New session", Some("new")),
        ("session.clear", "Clear session", Some("clear")),
        ("session.copy.id", "Copy session ID", None),
    ] {
        let entry = views.iter().find(|entry| entry.id == id).unwrap();
        assert!(entry.palette, "{id}");
        assert_eq!(entry.title.as_deref(), Some(title));
        assert_eq!(entry.group.as_deref(), Some("Session"));
        assert_eq!(entry.slash.as_ref().map(|s| s.name.as_str()), slash);
    }
    for (id, slash) in [
        ("model.list", "models"),
        ("agent.list", "agents"),
        ("variant.list", "variants"),
        ("prompt.skills", "skills"),
    ] {
        let entry = views.iter().find(|view| view.id == id).unwrap();
        assert_eq!(entry.slash.as_ref().unwrap().name, slash);
        if id != "variant.list" {
            assert!(entry.palette);
        }
    }
    let undo = views.iter().find(|v| v.id == "session.undo").unwrap();
    assert!(undo.slash.is_none() && !undo.palette);
    assert!(ui.keymap.shortcut("session.new").is_some());
}
