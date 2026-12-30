use super::*;
use serde_json::json;

#[test]
fn home_only_and_invalid_config_use_pinned_defaults() {
    assert_eq!(config_path(None), None);
    assert_eq!(
        config_path(Some("/fixture".into())),
        Some("/fixture/.config/agstui/cli.json".into())
    );
    let (defaults, notice) = load(None);
    assert!(notice.is_none());
    let value = defaults.to_value();
    assert_eq!(value["scroll"], json!({"speed":3.5,"acceleration":true}));
    assert_eq!(
        value["session"],
        json!({"scrollbar":true,"submit_scroll":"keep","verbosity":"low","grouping":"auto","thinking":"show","markdown":"rendered"})
    );
    assert_eq!(value["theme"], json!({"mode":"dark","name":"cursor"}));
    assert_eq!(
        value["tabs"],
        json!({"layout":"horizontal","indicators":"status"})
    );
    assert_eq!(value["terminal"]["copy"], "select");
    assert_eq!(value["animations"], true);
    assert_eq!(value["mouse"], true);
    for invalid in ["{", r#"{"mouse":"yes"}"#] {
        let (info, notice) = resolve(Some(invalid));
        assert_eq!(info, defaults);
        assert!(notice.is_some());
    }
}

#[test]
fn preferences_merge_without_changing_safety_policy() {
    let (info, notice) = resolve(Some(
        r#"{// own preferences
    "scroll":{"speed":2},"mouse":false,"session":{"permissions":"autoaccept"},
    "experimental":{"client-mcp":true,"terminal-results":false,"rich_media":true},
    "plugins":["other"],"keybinds":{"model.dialog.provider":"ctrl+p"}}"#,
    ));
    assert!(notice.is_none());
    let value = info.to_value();
    assert_eq!(value["scroll"], json!({"speed":2.0,"acceleration":true}));
    assert_eq!(value["mouse"], false);
    assert!(value["session"]["permissions"].is_null());
    assert_eq!(
        value["plugins"],
        json!(["-opencode.home.footer", "-opencode.btw"])
    );
    assert_eq!(
        value["experimental"],
        json!({"terminal-results":true,"client-mcp":false})
    );
    assert_eq!(value["keybinds"]["model.dialog.provider"], false);
}
