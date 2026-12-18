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

#[cfg(debug_assertions)]
#[tokio::test]
async fn broker_launch_rejects_loose_router_root_even_with_private_leaf() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let leaf = root.join("broker");
    std::fs::create_dir(&leaf).unwrap();
    std::fs::set_permissions(&leaf, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
    let endpoint = BrokerEndpoint {
        path: leaf.join("broker.sock"),
        authenticator: Arc::new(FixtureUidAuthenticator),
    };
    assert!(matches!(endpoint.connect().await,Err(e) if e.kind()==io::ErrorKind::PermissionDenied));
}

#[test]
fn default_paths_use_the_trusted_home_and_build_profile() {
    let home = Path::new("/Users/fixture");
    let root = default_router_root(home);
    let expected = if cfg!(debug_assertions) {
        ".codex-router-debug/broker"
    } else {
        ".codex-router/broker"
    };
    assert_eq!(root.join("broker"), home.join(expected));
}

#[cfg(target_vendor = "apple")]
#[test]
fn only_whole_apple_alias_components_are_expanded() {
    for (given, expected) in [
        ("/tmp/test", "/private/tmp/test"),
        ("/var/folders/test", "/private/var/folders/test"),
        ("/tmpfile", "/tmpfile"),
        ("/variant", "/variant"),
    ] {
        assert_eq!(socket_path(Path::new(given)), Path::new(expected));
    }
}

#[cfg(debug_assertions)]
#[tokio::test]
async fn isolated_router_requires_both_private_directories_and_never_dials_production() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let root = base.join("debug");
    let broker = root.join("broker");
    std::fs::create_dir_all(&broker).unwrap();
    let set_mode = |dir: &Path, mode| {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap()
    };
    set_mode(&root, 0o700);
    set_mode(&broker, 0o700);
    let paths = broker_socket_paths_for_router_root(&root).unwrap();
    assert_eq!(paths.mint, broker.join("mint.sock"));
    assert_eq!(paths.broker, broker.join("broker.sock"));
    assert_eq!(paths.mcp_session, broker.join("mcp-session.sock"));
    assert!(broker_socket_paths_for_router_root(Path::new("relative")).is_err());
    let alias = base.join("alias");
    symlink(&root, &alias).unwrap();
    assert!(broker_socket_paths_for_router_root(&alias).is_err());
    for path in [&root, &broker] {
        set_mode(path, 0o755);
        assert!(
            matches!(broker_socket_paths_for_router_root(&root),Err(e) if e.kind()==io::ErrorKind::PermissionDenied)
        );
        set_mode(path, 0o700);
    }
    let prod = base.join(".codex-router");
    std::fs::rename(&root, &prod).unwrap();
    assert!(
        matches!(broker_socket_paths_for_router_root(&prod),Err(e) if e.kind()==io::ErrorKind::PermissionDenied)
    );
    for leaf in ["broker", "broker-debug"] {
        let endpoint = BrokerEndpoint {
            path: prod.join(leaf).join("broker.sock"),
            authenticator: Arc::new(FixtureUidAuthenticator),
        };
        assert!(
            matches!(endpoint.connect().await,Err(e) if e.kind()==io::ErrorKind::PermissionDenied)
        );
    }
}
