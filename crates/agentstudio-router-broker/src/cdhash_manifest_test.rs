use super::*;
use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};

fn manifest() -> ManifestFile {
    ManifestFile {
        schema_version: 1,
        team_id: TEAM.into(),
        release_version: "0.1.0".into(),
        target_triple: "aarch64-apple-darwin".into(),
        entries: vec![ManifestEntry {
            binary: "agentstudio-gateway".into(),
            identifier: "dev.shravansunder.agentstudio-gateway".into(),
            sha256_hex: "12".repeat(32),
            cdhash_hex: "ab".repeat(20),
        }],
    }
}

fn sign_manifest(file: &ManifestFile) -> (Vec<u8>, DetachedSignature, [u8; 32]) {
    let key = Ed25519KeyPair::from_seed_unchecked(&[17; 32]).unwrap();
    sign_with_key(file, &key)
}

fn sign_with_key(
    file: &ManifestFile,
    key: &Ed25519KeyPair,
) -> (Vec<u8>, DetachedSignature, [u8; 32]) {
    let public = key.public_key().as_ref().try_into().unwrap();
    let raw = serde_json::to_vec(file).unwrap();
    let sig = DetachedSignature {
        schema_version: 1,
        algorithm: "ed25519".into(),
        key_id: key_id(&public),
        signature_base64: STANDARD.encode(key.sign(&signed_message(&raw)).as_ref()),
    };
    (raw, sig, public)
}

pub(crate) fn signed_fixture() -> (Vec<u8>, Vec<u8>, [u8; 32]) {
    let (raw, sig, public) = sign_manifest(&manifest());
    (raw, serde_json::to_vec(&sig).unwrap(), public)
}

#[test]
fn detached_tui_files_round_trip_under_the_router_names() {
    assert_eq!(TUI_CDHASH_MANIFEST_FILE, "tui-cdhash-manifest.json");
    assert_eq!(TUI_CDHASH_MANIFEST_SIG_FILE, "tui-cdhash-manifest.sig.json");
    let file = manifest();
    let (raw, signature, public) = sign_with_key(&file, &Ed25519KeyPair::generate().unwrap());
    let detached = serde_json::to_vec(&signature).unwrap();
    let verified =
        CdhashManifest::verify(&raw, &detached, &public, MIN_TUI_RELEASE_VERSION).unwrap();
    assert_eq!(verified.pin(&file.entries[0].identifier), Some(&[0xab; 20]));
}

#[test]
fn rejects_invalid_detached_metadata_even_with_a_valid_signature() {
    let (raw, detached, public) = signed_fixture();
    let signature = || serde_json::from_slice::<DetachedSignature>(&detached).unwrap();
    for invalid in [
        DetachedSignature {
            schema_version: 2,
            ..signature()
        },
        DetachedSignature {
            algorithm: "ed25519ph".into(),
            ..signature()
        },
        DetachedSignature {
            key_id: "0000000000000000".into(),
            ..signature()
        },
    ] {
        let detached = serde_json::to_vec(&invalid).unwrap();
        assert!(CdhashManifest::verify(&raw, &detached, &public, MIN_TUI_RELEASE_VERSION).is_err());
    }
}

#[test]
fn rejects_signed_manifests_with_invalid_identity_or_entries() {
    let mut duplicate = manifest();
    duplicate.entries.extend(manifest().entries);
    for invalid in [
        ManifestFile {
            schema_version: 2,
            ..manifest()
        },
        ManifestFile {
            team_id: "OTHERTEAM1".into(),
            ..manifest()
        },
        ManifestFile {
            entries: Vec::new(),
            ..manifest()
        },
        duplicate,
    ] {
        // Sign the altered bytes to reach policy validation after signature verification.
        let (raw, sig, public) = sign_manifest(&invalid);
        let detached = serde_json::to_vec(&sig).unwrap();
        assert!(CdhashManifest::verify(&raw, &detached, &public, MIN_TUI_RELEASE_VERSION).is_err());
    }
}

#[test]
fn authenticates_raw_bytes_and_enforces_floor() {
    let (mut raw, sig, public) = signed_fixture();
    let verified = CdhashManifest::verify(&raw, &sig, &public, MIN_TUI_RELEASE_VERSION).unwrap();
    assert_eq!(
        verified.pin("dev.shravansunder.agentstudio-gateway"),
        Some(&[0xab; 20])
    );
    assert!(
        CdhashManifest::verify(
            &raw,
            &sig,
            &public,
            ReleaseVersion {
                patch: 1,
                ..MIN_TUI_RELEASE_VERSION
            }
        )
        .is_err()
    );
    raw.push(b' ');
    assert!(CdhashManifest::verify(&raw, &sig, &public, MIN_TUI_RELEASE_VERSION).is_err());
}
