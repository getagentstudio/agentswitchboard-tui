use agentstudio_router_broker::cdhash_manifest::{
    CdhashManifest, DetachedSignature, MANIFEST_SIGNATURE_ALGORITHM, MIN_TUI_RELEASE_VERSION,
    ML_DSA_65_PUBLIC_KEY_BYTES, ML_DSA_65_SIGNATURE_BYTES, ManifestEntry, ManifestFile,
    ReleaseVersion, TEAM, TUI_CDHASH_MANIFEST_FILE, TUI_CDHASH_MANIFEST_SIG_FILE, key_id,
    lowercase_hex, parse_signing_seed_base64, signed_message,
};
use aws_lc_rs::{
    digest::{SHA512, digest},
    signature::{KeyPair, ML_DSA_65_SIGNING, PqdsaKeyPair},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Serialize;
use std::{
    env, fs,
    io::{self, Write},
    path::Path,
};
use zeroize::Zeroizing;

type SignerError = Box<dyn std::error::Error>;
type PublicKey = Box<[u8; ML_DSA_65_PUBLIC_KEY_BYTES]>;

fn signing_key() -> Result<PqdsaKeyPair, SignerError> {
    let encoded = Zeroizing::new(
        env::var("AGSTUI_MANIFEST_SIGNING_SEED_B64").map_err(|_| "missing signing seed")?,
    );
    let seed = parse_signing_seed_base64(&encoded).map_err(|_| "invalid signing seed")?;
    PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, &*seed).map_err(|_| "invalid signing seed".into())
}

fn public_key(key: &PqdsaKeyPair) -> Result<PublicKey, SignerError> {
    Box::<[u8]>::from(key.public_key().as_ref())
        .try_into()
        .map_err(|_| "invalid public key length".into())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PublicKeyRecord {
    schema_version: u8,
    algorithm: &'static str,
    key_id: String,
    public_key_bytes: usize,
    public_key_base64: String,
}

fn print_public_key() -> Result<(), SignerError> {
    let public = public_key(&signing_key()?)?;
    let record = PublicKeyRecord {
        schema_version: 1,
        algorithm: MANIFEST_SIGNATURE_ALGORITHM,
        key_id: key_id(&public),
        public_key_bytes: public.len(),
        public_key_base64: STANDARD.encode(public.as_slice()),
    };
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(&mut stdout, &record)?;
    writeln!(stdout)?;
    Ok(())
}

fn main() -> Result<(), SignerError> {
    let mut args = env::args_os().skip(1);
    let (tag, output) = match (args.next(), args.next(), args.next()) {
        (Some(flag), None, None) if flag == "--print-public-key" => return print_public_key(),
        (Some(tag), Some(output), None) if output != "--print-public-key" => (tag, output),
        _ => {
            return Err(
                "expected --print-public-key or a tag and --check-tag or output directory".into(),
            );
        }
    };
    let version = tag
        .to_str()
        .and_then(|tag| tag.strip_prefix('v'))
        .ok_or("expected vMAJOR.MINOR.PATCH")?;
    if version.parse::<ReleaseVersion>()? < MIN_TUI_RELEASE_VERSION {
        return Err("release below minimum".into());
    }
    if output == "--check-tag" {
        return Ok(());
    }
    sign_manifest(version, Path::new(&output))
}

fn sign_manifest(version: &str, root: &Path) -> Result<(), SignerError> {
    let mut entries = Vec::new();
    for (name, variable) in [
        ("agentstudio-gateway", "AGSTUI_GATEWAY_CDHASH"),
        ("agentstudio-daemon", "DAEMON_CDHASH"),
        ("agstui-ui", "AGSTUI_UI_CDHASH"),
        ("agstui", "LAUNCHER_CDHASH"),
    ] {
        let hash = digest(&SHA512, &fs::read(root.join(name))?);
        entries.push(ManifestEntry {
            binary: name.into(),
            identifier: format!("dev.shravansunder.{name}"),
            sha512_hex: lowercase_hex(hash.as_ref()),
            cdhash_hex: env::var(variable)?,
        });
    }
    let raw = serde_json::to_vec(&ManifestFile {
        schema_version: 1,
        release_version: version.into(),
        target_triple: "aarch64-apple-darwin".into(),
        team_id: TEAM.into(),
        entries,
    })?;
    let key = signing_key()?;
    let public = public_key(&key)?;
    let mut bytes = vec![0_u8; ML_DSA_65_SIGNATURE_BYTES];
    let written = key
        .sign(&signed_message(&raw), &mut bytes)
        .map_err(|_| "manifest signing failed")?;
    if written != ML_DSA_65_SIGNATURE_BYTES {
        return Err("invalid signature length".into());
    }
    let signature = serde_json::to_vec(&DetachedSignature {
        schema_version: 1,
        algorithm: MANIFEST_SIGNATURE_ALGORITHM.into(),
        key_id: key_id(&public),
        signature_base64: STANDARD.encode(bytes),
    })?;
    CdhashManifest::verify(&raw, &signature, &public, MIN_TUI_RELEASE_VERSION)?;
    fs::write(root.join(TUI_CDHASH_MANIFEST_FILE), raw)?;
    fs::write(root.join(TUI_CDHASH_MANIFEST_SIG_FILE), signature)?;
    Ok(())
}
