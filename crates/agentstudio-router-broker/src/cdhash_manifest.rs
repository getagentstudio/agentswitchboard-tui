use aws_lc_rs::{
    digest::{SHA512, digest},
    signature::{ML_DSA_65, UnparsedPublicKey},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use zeroize::Zeroizing;

pub const TEAM: &str = "974QD84WVC";
pub const TUI_CDHASH_MANIFEST_FILE: &str = "tui-cdhash-manifest.json";
pub const TUI_CDHASH_MANIFEST_SIG_FILE: &str = "tui-cdhash-manifest.sig.json";
pub const ML_DSA_65_SEED_BYTES: usize = 32;
pub const ML_DSA_65_PUBLIC_KEY_BYTES: usize = 1_952;
pub const ML_DSA_65_SIGNATURE_BYTES: usize = 3_309;
pub const MANIFEST_SIGNATURE_ALGORITHM: &str = "ml-dsa-65";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReleaseVersion {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}
pub const MIN_TUI_RELEASE_VERSION: ReleaseVersion = ReleaseVersion {
    major: 0,
    minor: 1,
    patch: 0,
};
#[derive(Debug, thiserror::Error)]
#[error("release manifest verification failed")]
pub struct InvalidManifest;
impl std::str::FromStr for ReleaseVersion {
    type Err = InvalidManifest;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut parts = s.split('.');
        let mut number = || {
            let part = parts.next().ok_or(InvalidManifest)?;
            let value = part.parse::<u64>().map_err(|_| InvalidManifest)?;
            if value.to_string() != part {
                return Err(InvalidManifest);
            }
            Ok(value)
        };
        let version = Self {
            major: number()?,
            minor: number()?,
            patch: number()?,
        };
        if parts.next().is_some() {
            return Err(InvalidManifest);
        }
        Ok(version)
    }
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ManifestEntry {
    pub binary: String,
    pub identifier: String,
    pub sha512_hex: String,
    pub cdhash_hex: String,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ManifestFile {
    pub schema_version: u8,
    pub release_version: String,
    pub target_triple: String,
    pub team_id: String,
    pub entries: Vec<ManifestEntry>,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DetachedSignature {
    pub schema_version: u8,
    pub algorithm: String,
    pub key_id: String,
    pub signature_base64: String,
}

pub fn signed_message(raw: &[u8]) -> Vec<u8> {
    [b"switchboard-tui-cdhash-manifest-v1\0".as_slice(), raw].concat()
}
pub fn lowercase_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    text
}
pub fn key_id(public: &[u8; ML_DSA_65_PUBLIC_KEY_BYTES]) -> String {
    lowercase_hex(digest(&SHA512, public).as_ref())
        .chars()
        .take(16)
        .collect()
}

pub fn parse_signing_seed_base64(
    input: &str,
) -> Result<Zeroizing<[u8; ML_DSA_65_SEED_BYTES]>, InvalidManifest> {
    let trimmed = Zeroizing::new(input.trim_ascii().to_owned());
    if trimmed.is_empty() {
        return Err(InvalidManifest);
    }
    let decoded = Zeroizing::new(
        STANDARD
            .decode(trimmed.as_bytes())
            .map_err(|_| InvalidManifest)?,
    );
    if decoded.len() != ML_DSA_65_SEED_BYTES {
        return Err(InvalidManifest);
    }
    let mut seed = Zeroizing::new([0; ML_DSA_65_SEED_BYTES]);
    seed.copy_from_slice(&decoded);
    Ok(seed)
}

pub fn decode_hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != N * 2
        || !text
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return None;
    }
    let mut out = [0; N];
    for (byte, pair) in out.iter_mut().zip(text.as_bytes().as_chunks::<2>().0) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(out)
}

pub struct CdhashManifest {
    pins: BTreeMap<String, [u8; 20]>,
}
impl CdhashManifest {
    pub fn verify(
        raw: &[u8],
        detached: &[u8],
        public: &[u8; ML_DSA_65_PUBLIC_KEY_BYTES],
        floor: ReleaseVersion,
    ) -> Result<Self, InvalidManifest> {
        let signature: DetachedSignature =
            serde_json::from_slice(detached).map_err(|_| InvalidManifest)?;
        if signature.schema_version != 1
            || signature.algorithm != MANIFEST_SIGNATURE_ALGORITHM
            || signature.key_id != key_id(public)
        {
            return Err(InvalidManifest);
        }
        let bytes = STANDARD
            .decode(signature.signature_base64)
            .map_err(|_| InvalidManifest)?;
        if bytes.len() != ML_DSA_65_SIGNATURE_BYTES {
            return Err(InvalidManifest);
        }
        UnparsedPublicKey::new(&ML_DSA_65, public.as_slice())
            .verify(&signed_message(raw), &bytes)
            .map_err(|_| InvalidManifest)?;
        let manifest: ManifestFile = serde_json::from_slice(raw).map_err(|_| InvalidManifest)?;
        if manifest.schema_version != 1
            || manifest.release_version.parse::<ReleaseVersion>()?
                < floor.max(MIN_TUI_RELEASE_VERSION)
            || manifest.team_id != TEAM
            || manifest.entries.is_empty()
            || manifest.target_triple != "aarch64-apple-darwin"
        {
            return Err(InvalidManifest);
        }
        let mut pins = BTreeMap::new();
        let mut names = BTreeSet::new();
        for entry in manifest.entries {
            let pin = decode_hex(&entry.cdhash_hex).ok_or(InvalidManifest)?;
            if entry.binary.is_empty()
                || entry.identifier != format!("dev.shravansunder.{}", entry.binary)
                || !names.insert(entry.binary)
                || pins.insert(entry.identifier, pin).is_some()
                || decode_hex::<64>(&entry.sha512_hex).is_none()
            {
                return Err(InvalidManifest);
            }
        }
        Ok(Self { pins })
    }
    pub fn pin(&self, id: &str) -> Option<&[u8; 20]> {
        self.pins.get(id)
    }
}
#[cfg(test)]
#[path = "cdhash_manifest_test.rs"]
pub(crate) mod tests;
