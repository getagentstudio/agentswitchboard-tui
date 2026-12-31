use super::workspace_label;

#[test]
fn workspace_names_replace_suffixes_only_when_readable() {
    for (id, name, fallback) in [
        (
            "01938a3e-7c2d-7a11-8b22-3344556655a1",
            "Switchboard",
            "Workspace 55a1",
        ),
        (
            "01938a3e-7c2d-7a11-8b22-334455666a04",
            "Sunstack Workflows",
            "Workspace 6a04",
        ),
    ] {
        assert_eq!(workspace_label(id, Some(name)), name);
        assert_eq!(workspace_label(id, None), fallback);
        assert_eq!(workspace_label(id, Some("  ")), fallback);
    }
}
