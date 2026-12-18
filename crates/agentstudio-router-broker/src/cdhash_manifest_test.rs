use super::*;
use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};
pub(crate) fn signed_fixture() -> (Vec<u8>, Vec<u8>, [u8; 32]) {
    let key = Ed25519KeyPair::from_seed_unchecked(&[17; 32]).unwrap();
    let public = key.public_key().as_ref().try_into().unwrap();
    let raw = serde_json::to_vec(&ManifestFile {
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
    })
    .unwrap();
    let sig = DetachedSignature {
        schema_version: 1,
        algorithm: "ed25519".into(),
        key_id: key_id(&public),
        signature_base64: STANDARD.encode(key.sign(&signed_message(&raw)).as_ref()),
    };
    (raw, serde_json::to_vec(&sig).unwrap(), public)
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
