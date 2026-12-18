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
fn a_loaded_identity_pins_the_key_its_private_key_signs_with() {
    // Arrange: two identities, so a load that read the wrong file or made a key up differs.
    let directory = tempfile::tempdir().unwrap();
    let written = MlDsa65DaemonIdentity::generate(directory.path(), "daemon-a").unwrap();
    let other = MlDsa65DaemonIdentity::generate(directory.path(), "daemon-b").unwrap();

    // Act
    let loaded = MlDsa65DaemonIdentity::load(
        &written.tls_files().certificate,
        &written.tls_files().private_key,
    )
    .unwrap();

    // Assert
    assert!(
        loaded.raw_public_key() == written.raw_public_key(),
        "the loaded identity pins another key than its private key's"
    );
    assert!(loaded.raw_public_key() != other.raw_public_key());
    assert_eq!(
        loaded.tls_files().private_key,
        written.tls_files().private_key
    );
}

#[test]
fn a_private_key_that_is_not_ml_dsa_65_is_refused_without_its_bytes() {
    // Arrange: a P-256 PKCS #8 key in a well-formed PEM block.
    let directory = tempfile::tempdir().unwrap();
    let identity = MlDsa65DaemonIdentity::generate(directory.path(), "daemon").unwrap();
    let p256 = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let pem = p256.serialize_pem();
    let wrong_key = directory.path().join("p256.key");
    std::fs::write(&wrong_key, &pem).unwrap();
    let not_pem = directory.path().join("not-pem.key");
    std::fs::write(&not_pem, "not a key").unwrap();

    // Act
    let refused = MlDsa65DaemonIdentity::load(&identity.tls_files().certificate, &wrong_key);
    let unparsed = MlDsa65DaemonIdentity::load(&identity.tls_files().certificate, &not_pem);

    // Assert
    let Err(PeerError::Identity(message)) = refused else {
        panic!("a P-256 key was taken as the daemon's identity");
    };
    assert_eq!(message, "the private key is not an ML-DSA-65 key");
    assert!(matches!(unparsed, Err(PeerError::Identity(_))));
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

#[test]
fn the_tls_key_proves_possession_to_aws_lc() {
    let identity = MlDsa65DaemonIdentity::generate_ephemeral().unwrap();
    let key = UnparsedPublicKey::new(&ML_DSA_65, identity.raw_public_key().as_slice());
    let proof = identity.sign_pop(b"challenge").unwrap();
    key.verify(b"challenge", &proof).unwrap();
    assert!(key.verify(b"another challenge", &proof).is_err());
}
