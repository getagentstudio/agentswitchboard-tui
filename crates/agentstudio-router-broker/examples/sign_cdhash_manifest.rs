use agentstudio_router_broker::cdhash_manifest::{
    CdhashManifest, DetachedSignature, MIN_TUI_RELEASE_VERSION, ManifestEntry, ManifestFile,
    ReleaseVersion, TEAM, TUI_CDHASH_MANIFEST_FILE, TUI_CDHASH_MANIFEST_SIG_FILE, key_id,
    lowercase_hex, signed_message,
};
use aws_lc_rs::{
    digest::{SHA256, digest},
    signature::{Ed25519KeyPair, KeyPair},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::{env, fs, path::Path};
use zeroize::Zeroizing;

fn signing_key() -> Result<Ed25519KeyPair, &'static str> {
    let pem = Zeroizing::new(
        env::var("AGSTUI_MANIFEST_SIGNING_KEY_PEM").map_err(|_| "missing signing key")?,
    );
    let body = pem
        .trim()
        .strip_prefix("-----BEGIN PRIVATE KEY-----")
        .and_then(|s| s.strip_suffix("-----END PRIVATE KEY-----"))
        .ok_or("expected PKCS#8")?;
    let encoded = Zeroizing::new(body.split_whitespace().collect::<String>());
    let der = Zeroizing::new(
        STANDARD
            .decode(encoded.as_bytes())
            .map_err(|_| "invalid key encoding")?,
    );
    Ed25519KeyPair::from_pkcs8(&der).map_err(|_| "invalid signing key")
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args().skip(1);
    let tag = args.next().ok_or("expected tag")?;
    let version = tag.strip_prefix('v').ok_or("expected vMAJOR.MINOR.PATCH")?;
    if version.parse::<ReleaseVersion>()? < MIN_TUI_RELEASE_VERSION {
        return Err("release below minimum".into());
    }
    let output = args
        .next()
        .ok_or("expected output directory or --check-tag")?;
    if output == "--check-tag" {
        return Ok(());
    }
    let root = Path::new(&output);
    let mut entries = Vec::new();
    for (name, variable) in [
        ("agentstudio-gateway", "AGSTUI_GATEWAY_CDHASH"),
        ("agentstudio-daemon", "DAEMON_CDHASH"),
        ("agstui-ui", "AGSTUI_UI_CDHASH"),
        ("agstui", "LAUNCHER_CDHASH"),
    ] {
        let hash = digest(&SHA256, &fs::read(root.join(name))?);
        entries.push(ManifestEntry {
            binary: name.into(),
            identifier: format!("dev.shravansunder.{name}"),
            sha256_hex: lowercase_hex(hash.as_ref()),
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
    let public = key.public_key().as_ref().try_into()?;
    let signature = serde_json::to_vec(&DetachedSignature {
        schema_version: 1,
        algorithm: "ed25519".into(),
        key_id: key_id(&public),
        signature_base64: STANDARD.encode(key.sign(&signed_message(&raw)).as_ref()),
    })?;
    CdhashManifest::verify(&raw, &signature, &public, MIN_TUI_RELEASE_VERSION)?;
    fs::write(root.join(TUI_CDHASH_MANIFEST_FILE), raw)?;
    fs::write(root.join(TUI_CDHASH_MANIFEST_SIG_FILE), signature)?;
    Ok(())
}
