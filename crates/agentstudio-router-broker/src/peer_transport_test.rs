use super::*;
#[test]
fn release_clients_require_pins_and_router_always_requires_its_identifier() {
    let auth = MacOsPeerAuthenticator {
        debug: false,
        tui: None,
        router: None,
    };
    assert!(auth.identity(BrokerRole::Gateway).is_err());
    assert!(auth.identity(BrokerRole::Daemon).is_err());
    assert_eq!(
        auth.identity(BrokerRole::RouterBroker).unwrap(),
        ("dev.shravansunder.codex-router".to_string(), None)
    );
}

#[test]
fn rejects_symlinks_and_nonprivate_broker_directories() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let private = root.join("private");
    std::fs::create_dir(&private).unwrap();
    std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(BrokerSocketPaths::fixture(&private).is_ok());
    let alias = root.join("alias");
    symlink(&private, &alias).unwrap();
    assert!(BrokerSocketPaths::fixture(&alias).is_err());
    std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o750)).unwrap();
    assert!(BrokerSocketPaths::fixture(&private).is_err());
}
