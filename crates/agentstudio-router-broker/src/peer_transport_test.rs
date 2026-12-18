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
    let upper_temp = tempfile::tempdir().unwrap();
    let upper_prod = upper_temp
        .path()
        .canonicalize()
        .unwrap()
        .join(".CODEX-ROUTER");
    create_private_tree(&upper_prod, "broker");
    assert_denied(broker_socket_paths_for_router_root(&upper_prod));
    for root in [&prod, &upper_prod] {
        for leaf in ["broker", "broker-debug", "sub/broker"] {
            assert_dial_denied(&create_private_tree(root, leaf)).await;
        }
    }
}

fn create_private_tree(root: &Path, leaf: &str) -> PathBuf {
    use std::os::unix::fs::DirBuilderExt;
    let path = root.join(leaf);
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&path)
        .unwrap();
    path
}

#[track_caller]
fn assert_denied<T>(result: io::Result<T>) {
    assert_eq!(
        result.err().map(|e| e.kind()),
        Some(io::ErrorKind::PermissionDenied)
    );
}

async fn assert_dial_denied(parent: &Path) {
    let endpoint = BrokerEndpoint {
        path: parent.join("broker.sock"),
        authenticator: Arc::new(FixtureUidAuthenticator),
    };
    assert_denied(endpoint.connect().await);
}

#[cfg(not(debug_assertions))]
#[tokio::test]
async fn release_profile_enforces_production_root_and_refuses_debug_roots() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let prod = base.join(".codex-router");
    let broker = create_private_tree(&prod, "broker");
    let paths = checked_socket_paths(&prod).unwrap();
    assert_eq!(paths.mint, broker.join("mint.sock"));
    assert_eq!(paths.broker, broker.join("broker.sock"));
    assert_eq!(paths.mcp_session, broker.join("mcp-session.sock"));
    for path in [&prod, &broker] {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_denied(checked_socket_paths(&prod));
        assert_dial_denied(&broker).await;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let root_alias = base.join("alias");
    symlink(&prod, &root_alias).unwrap();
    let other_root = base.join("other-root");
    std::fs::create_dir(&other_root).unwrap();
    std::fs::set_permissions(&other_root, std::fs::Permissions::from_mode(0o700)).unwrap();
    symlink(&broker, other_root.join("broker")).unwrap();
    for root in [root_alias, other_root] {
        assert_denied(checked_socket_paths(&root));
        assert_dial_denied(&root.join("broker")).await;
    }
    for name in [".codex-router", ".CODEX-ROUTER"] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap().join(name);
        for leaf in [
            "broker-debug",
            "other",
            "BROKER",
            "sub/broker",
            ".codex-router/broker",
        ] {
            assert_dial_denied(&create_private_tree(&root, leaf)).await;
        }
    }
    for name in [".codex-router-debug", ".CODEX-ROUTER-DEBUG"] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap().join(name);
        for leaf in ["broker", "sub/broker"] {
            let path = create_private_tree(&root, leaf);
            assert_denied(checked_socket_paths(path.parent().unwrap()));
            assert_dial_denied(&path).await;
        }
    }
    assert_eq!(
        default_router_root(Path::new("/Users/fixture")),
        Path::new("/Users/fixture/.codex-router")
    );
    let auth = MacOsPeerAuthenticator::for_local_client();
    assert_eq!(
        auth.identity(BrokerRole::RouterBroker).unwrap(),
        ("dev.shravansunder.codex-router".to_owned(), None)
    );
    for role in [BrokerRole::Gateway, BrokerRole::Daemon] {
        assert_denied(auth.identity(role));
    }
}
