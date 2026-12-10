//! The daemon identity's private key on disk: readable by its owner only,
//! and never written over an existing key.

use super::*;

#[cfg(unix)]
#[test]
fn the_private_key_is_written_readable_by_its_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();

    let identity = MlDsa65DaemonIdentity::generate(directory.path(), "link-daemon").unwrap();

    let key_mode = std::fs::metadata(&identity.tls_files().private_key)
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(key_mode & 0o777, 0o600);
}

#[test]
fn an_identity_is_never_written_over_an_existing_key() {
    let directory = tempfile::tempdir().unwrap();
    MlDsa65DaemonIdentity::generate(directory.path(), "link-daemon").unwrap();

    let second = MlDsa65DaemonIdentity::generate(directory.path(), "link-daemon");

    assert!(
        matches!(second, Err(PeerError::Io(error)) if error.kind() == std::io::ErrorKind::AlreadyExists)
    );
}
