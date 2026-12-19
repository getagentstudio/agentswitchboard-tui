use super::*;
use aws_lc_rs::signature::{KeyPair, ML_DSA_65_SIGNING, PqdsaKeyPair};

type PublicKey = Box<[u8; ML_DSA_65_PUBLIC_KEY_BYTES]>;

fn manifest() -> ManifestFile {
    ManifestFile {
        schema_version: 1,
        team_id: TEAM.into(),
        release_version: "0.1.0".into(),
        target_triple: "aarch64-apple-darwin".into(),
        entries: vec![ManifestEntry {
            binary: "agentstudio-gateway".into(),
            identifier: "dev.shravansunder.agentstudio-gateway".into(),
            sha512_hex: "12".repeat(64),
            cdhash_hex: "ab".repeat(20),
        }],
    }
}

fn sign_manifest(file: &ManifestFile) -> (Vec<u8>, DetachedSignature, PublicKey) {
    let key = PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, &[17; 32]).unwrap();
    sign_with_key(file, &key)
}

fn sign_with_key(
    file: &ManifestFile,
    key: &PqdsaKeyPair,
) -> (Vec<u8>, DetachedSignature, PublicKey) {
    let public: PublicKey = Box::<[u8]>::from(key.public_key().as_ref())
        .try_into()
        .unwrap();
    let raw = serde_json::to_vec(file).unwrap();
    let mut bytes = vec![0_u8; ML_DSA_65_SIGNATURE_BYTES];
    let written = key.sign(&signed_message(&raw), &mut bytes).unwrap();
    assert_eq!(written, 3_309);
    let sig = DetachedSignature {
        schema_version: 1,
        algorithm: MANIFEST_SIGNATURE_ALGORITHM.into(),
        key_id: key_id(&public),
        signature_base64: STANDARD.encode(bytes),
    };
    (raw, sig, public)
}

pub(crate) fn signed_fixture() -> (Vec<u8>, Vec<u8>, PublicKey) {
    let (raw, sig, public) = sign_manifest(&manifest());
    (raw, serde_json::to_vec(&sig).unwrap(), public)
}

#[test]
fn detached_tui_files_round_trip_under_the_router_names() {
    assert_eq!(TUI_CDHASH_MANIFEST_FILE, "tui-cdhash-manifest.json");
    assert_eq!(TUI_CDHASH_MANIFEST_SIG_FILE, "tui-cdhash-manifest.sig.json");
    let file = manifest();
    let (raw, signature, public) = sign_manifest(&file);
    assert_eq!(
        signed_message(&raw),
        [b"switchboard-tui-cdhash-manifest-v1\0".as_slice(), &raw].concat()
    );
    assert_eq!(signature.algorithm, "ml-dsa-65");
    assert_eq!(public.len(), 1_952);
    assert_eq!(
        STANDARD.decode(&signature.signature_base64).unwrap().len(),
        3_309
    );
    let hash = digest(&aws_lc_rs::digest::SHA512, public.as_slice());
    let expected_id = format!(
        "{:016x}",
        u64::from_be_bytes(hash.as_ref()[..8].try_into().unwrap())
    );
    assert_eq!(signature.key_id, expected_id);
    assert!(
        std::str::from_utf8(&raw)
            .unwrap()
            .contains(&format!(r#""sha512Hex":"{}""#, "12".repeat(64)))
    );
    let detached = serde_json::to_vec(&signature).unwrap();
    let verified =
        CdhashManifest::verify(&raw, &detached, &public, MIN_TUI_RELEASE_VERSION).unwrap();
    assert_eq!(verified.pin(&file.entries[0].identifier), Some(&[0xab; 20]));
}

#[test]
fn rejects_invalid_detached_metadata_even_with_a_valid_signature() {
    let (raw, detached, public) = signed_fixture();
    let signature = || serde_json::from_slice::<DetachedSignature>(&detached).unwrap();
    // Both legacy labels must be rejected even on an otherwise valid envelope.
    let legacy = concat!("ed", "25519");
    for invalid in [
        DetachedSignature {
            schema_version: 2,
            ..signature()
        },
        DetachedSignature {
            algorithm: legacy.into(),
            ..signature()
        },
        DetachedSignature {
            algorithm: format!("{legacy}ph"),
            ..signature()
        },
        DetachedSignature {
            algorithm: "ml-dsa-44".into(),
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
fn rejects_malformed_or_altered_signatures() {
    let (raw, mut signature, public) = sign_manifest(&manifest());
    let mut bytes = STANDARD.decode(&signature.signature_base64).unwrap();
    let mut extended = bytes.clone();
    extended.push(0);
    let shortened = STANDARD.encode(&bytes[..3_308]);
    bytes[0] ^= 1;
    for invalid in [
        shortened,
        STANDARD.encode(extended),
        STANDARD.encode(bytes),
        "!!".into(),
    ] {
        signature.signature_base64 = invalid;
        let detached = serde_json::to_vec(&signature).unwrap();
        assert!(CdhashManifest::verify(&raw, &detached, &public, MIN_TUI_RELEASE_VERSION).is_err());
    }
}

#[test]
fn rejects_a_signature_from_another_key_even_when_the_key_id_matches() {
    let file = manifest();
    let (raw, mut signature, _) = sign_manifest(&file);
    let other = PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, &[18; 32]).unwrap();
    let (_, _, public) = sign_with_key(&file, &other);
    signature.key_id = key_id(&public);
    let detached = serde_json::to_vec(&signature).unwrap();
    assert!(CdhashManifest::verify(&raw, &detached, &public, MIN_TUI_RELEASE_VERSION).is_err());
}

#[test]
fn rejects_signed_manifests_with_invalid_identity_or_entries() {
    let mut duplicate = manifest();
    duplicate.entries.extend(manifest().entries);
    let mut bad_pin = manifest();
    bad_pin.entries[0].cdhash_hex = "ab".repeat(19);
    let mut wrong_id = manifest();
    wrong_id.entries[0].identifier = "dev.shravansunder.agstui".into();
    let mut unnamed = manifest();
    unnamed.entries[0].binary.clear();
    unnamed.entries[0].identifier = "dev.shravansunder.".into();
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
        ManifestFile {
            target_triple: "x86_64-apple-darwin".into(),
            ..manifest()
        },
        duplicate,
        bad_pin,
        wrong_id,
        unnamed,
    ] {
        // Sign the altered bytes to reach policy validation after signature verification.
        let (raw, sig, public) = sign_manifest(&invalid);
        let detached = serde_json::to_vec(&sig).unwrap();
        assert!(CdhashManifest::verify(&raw, &detached, &public, MIN_TUI_RELEASE_VERSION).is_err());
    }
}

#[test]
fn rejects_signed_entries_with_malformed_digests() {
    for invalid in [
        "12".repeat(32),
        "12".repeat(63),
        "12".repeat(65),
        "AB".repeat(64),
    ] {
        let mut file = manifest();
        file.entries[0].sha512_hex = invalid;
        let (raw, sig, public) = sign_manifest(&file);
        let detached = serde_json::to_vec(&sig).unwrap();
        assert!(CdhashManifest::verify(&raw, &detached, &public, MIN_TUI_RELEASE_VERSION).is_err());
    }
}

#[test]
fn signing_seed_requires_exactly_32_bytes_of_standard_base64() {
    let seed = [0xfb; 32];
    let encoded = STANDARD.encode(seed);
    assert_eq!(*parse_signing_seed_base64(&encoded).unwrap(), seed);
    assert_eq!(
        *parse_signing_seed_base64(&format!(" \t{encoded}\r\n")).unwrap(),
        seed
    );
    for invalid in [
        STANDARD.encode([0; 31]),
        STANDARD.encode([0; 33]),
        String::new(),
        " \n".into(),
        "!!!!".into(),
        encoded.replace('+', "-"),
        encoded.trim_end_matches('=').into(),
    ] {
        assert!(parse_signing_seed_base64(&invalid).is_err());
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
