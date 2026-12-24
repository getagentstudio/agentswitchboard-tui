use super::{create_private_directories, validate_private_socket_parent};
use crate::fixture::fixture_session_source::{FixtureSessionSource, fixture_target};
use crate::unix_http::unix_gateway_server::{GatewayError, GatewayServer};
use std::fs::{self, Permissions};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::sync::Arc;

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

#[tokio::test]
async fn dead_gateway_socket_is_recovered_but_a_live_socket_is_never_replaced() {
    use std::os::unix::fs::MetadataExt;
    let tmp = tempfile::tempdir_in("/tmp").unwrap();
    set_mode(tmp.path(), 0o700);
    let path = tmp.path().join("gateway.sock");
    let bind = || {
        GatewayServer::bind(
            &path,
            Arc::new(FixtureSessionSource::default()),
            fixture_target(),
        )
    };
    drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
    let first = bind().await.unwrap();
    let inode = fs::metadata(&path).unwrap().ino();
    assert!(
        matches!(bind().await,Err(GatewayError::SocketIo(err)) if err.kind()==std::io::ErrorKind::AddrInUse)
    );
    assert_eq!(fs::metadata(&path).unwrap().ino(), inode);
    let _client = tokio::net::UnixStream::connect(&path).await.unwrap();
    drop(first);
    assert!(!path.exists());
    fs::write(&path, b"keep").unwrap();
    assert!(bind().await.is_err());
    assert_eq!(fs::read(path).unwrap(), b"keep");
}

#[track_caller]
fn assert_denied(path: &Path) {
    assert_eq!(
        validate_private_socket_parent(path).unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied,
        "{path:?}"
    );
}

#[test]
fn accepts_private_parent_under_sticky_tmp() {
    let tmp = tempfile::tempdir_in("/tmp").unwrap();
    set_mode(tmp.path(), 0o700);
    let socket = tmp.path().join("gateway.sock");
    let (original, dir, name) = validate_private_socket_parent(&socket).unwrap();
    assert_eq!(original, socket);
    assert_eq!(name, "gateway.sock");
    let expected = rustix::fs::stat(tmp.path()).unwrap();
    let actual = rustix::fs::fstat(dir).unwrap();
    assert_eq!(
        (actual.st_dev, actual.st_ino),
        (expected.st_dev, expected.st_ino)
    );
}

#[test]
fn rejects_symlinks_at_the_leaf_and_above_it() {
    let tmp = tempfile::tempdir().unwrap();
    set_mode(tmp.path(), 0o700);
    let alias = tmp.path().join("alias");
    symlink(tmp.path(), &alias).unwrap();
    let leaf = tmp.path().join("private");
    fs::create_dir(&leaf).unwrap();
    set_mode(&leaf, 0o700);

    assert_denied(&alias.join("gateway.sock"));
    assert_denied(&alias.join("private/gateway.sock"));
}

#[test]
fn writable_ancestors_need_sticky_bit_and_leaf_must_remain_private() {
    let tmp = tempfile::tempdir().unwrap();
    let leaf = tmp.path().join("private");
    fs::create_dir(&leaf).unwrap();
    set_mode(&leaf, 0o700);
    let socket = leaf.join("gateway.sock");
    for mode in [0o775, 0o777] {
        set_mode(tmp.path(), mode);
        assert_denied(&socket);
    }
    set_mode(tmp.path(), 0o1777);
    validate_private_socket_parent(&socket).unwrap();
    set_mode(&leaf, 0o755);
    assert_denied(&socket);
}

#[test]
fn rejects_relative_paths_dot_components_and_missing_names() {
    let tmp = tempfile::tempdir().unwrap();
    set_mode(tmp.path(), 0o700);
    for name in [
        "./gateway.sock",
        "missing/../gateway.sock",
        "gateway.sock/.",
        "gateway.sock/",
    ] {
        assert_denied(&tmp.path().join(name));
    }
    assert_denied(Path::new("profile/gateway.sock"));
    assert_denied(Path::new("/"));
}

#[tokio::test]
async fn bind_rejects_an_intermediate_symlink_before_creating_a_socket() {
    let tmp = tempfile::tempdir().unwrap();
    set_mode(tmp.path(), 0o700);
    let leaf = tmp.path().join("p");
    fs::create_dir(&leaf).unwrap();
    set_mode(&leaf, 0o700);
    let alias = tmp.path().join("a");
    symlink(tmp.path(), &alias).unwrap();
    let socket = alias.join("p/s");

    let result = GatewayServer::bind(
        &socket,
        Arc::new(FixtureSessionSource::default()),
        fixture_target(),
    )
    .await;
    assert!(matches!(
        result,
        Err(GatewayError::PrivateDirectoryRequired)
    ));
    assert!(!leaf.join("s").exists());
}

#[tokio::test]
async fn socket_cleanup_stays_in_the_verified_directory_after_a_rename() {
    let tmp = tempfile::tempdir().unwrap();
    set_mode(tmp.path(), 0o700);
    let leaf = tmp.path().join("p");
    fs::create_dir(&leaf).unwrap();
    set_mode(&leaf, 0o700);
    let socket = leaf.join("s");
    let server = GatewayServer::bind(
        &socket,
        Arc::new(FixtureSessionSource::default()),
        fixture_target(),
    )
    .await
    .unwrap();
    assert_eq!(
        fs::metadata(&socket).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let moved = tmp.path().join("m");
    fs::rename(&leaf, &moved).unwrap();
    fs::create_dir(&leaf).unwrap();
    fs::write(&socket, b"replacement").unwrap();
    drop(server);

    assert!(!moved.join("s").exists());
    assert_eq!(fs::read(&socket).unwrap(), b"replacement");
}

fn mode_of(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
}

/// A home whose default socket directories do not exist yet.
fn empty_home() -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    set_mode(tmp.path(), 0o700);
    let home = tmp.path().canonicalize().unwrap();
    (tmp, home)
}

const NAMES: [&str; 2] = [".agentstudio", "tui"];

#[test]
fn missing_socket_directories_are_made_private_and_pass_the_socket_check() {
    let (_tmp, home) = empty_home();
    create_private_directories(&home, &NAMES).unwrap();
    assert_eq!(mode_of(&home.join(".agentstudio")), 0o700);
    assert_eq!(mode_of(&home.join(".agentstudio/tui")), 0o700);
    let socket = home.join(".agentstudio/tui/gateway.sock");
    validate_private_socket_parent(&socket).unwrap();
    // A second start finds them and changes nothing.
    create_private_directories(&home, &NAMES).unwrap();
}

#[test]
fn an_existing_directory_keeps_its_mode_and_a_loose_one_is_still_refused() {
    let (_tmp, home) = empty_home();
    let shared = home.join(".agentstudio");
    fs::create_dir(&shared).unwrap();
    set_mode(&shared, 0o755);
    let socket = shared.join("tui/gateway.sock");
    create_private_directories(&home, &NAMES).unwrap();
    assert_eq!(mode_of(&shared), 0o755);
    validate_private_socket_parent(&socket).unwrap();

    set_mode(&shared.join("tui"), 0o755);
    create_private_directories(&home, &NAMES).unwrap();
    assert_eq!(mode_of(&shared.join("tui")), 0o755);
    assert_denied(&socket);
}

#[test]
fn nothing_is_made_through_a_symlink() {
    let (_tmp, home) = empty_home();
    let elsewhere = home.join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    symlink(&elsewhere, home.join(".agentstudio")).unwrap();
    create_private_directories(&home, &NAMES).unwrap_err();
    assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);

    let alias = home.join("alias");
    symlink(&elsewhere, &alias).unwrap();
    create_private_directories(&alias, &NAMES).unwrap_err();
    assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
}
