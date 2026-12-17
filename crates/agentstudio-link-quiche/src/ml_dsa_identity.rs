//! The daemon's ML-DSA-65 identity and the check of Central's ML-DSA-65
//! workspace ticket (pq-cryptography R4, R5; DEL-02 receipt §7).
//!
//! The identity is a raw 1,952-byte ML-DSA-65 key made by aws-lc-rs and
//! wrapped in a self-signed X.509 certificate by rcgen: the certificate is
//! only a carrier for TLS 1.3, and the gateway pins the raw key, never a
//! chain. The ticket check runs Central's v1 decoding and authority binding
//! (`workspace-capability-ticket`) and completes it with an empty-context
//! ML-DSA-65 signature verification.

use std::path::{Path, PathBuf};

use agentstudio_link_wire::TicketRefusalReason;
use aws_lc_rs::signature::{
    KeyPair as _, ML_DSA_65, ML_DSA_65_SIGNING, PqdsaKeyPair, UnparsedPublicKey,
};
use base64::Engine as _;
use rcgen::{CertificateParams, KeyPair, PKCS_ML_DSA_65};
use workspace_capability_ticket::{
    AuthorityContext, ML_DSA_65_PUBLIC_KEY_BYTES, SignatureCheckOutcome, TicketVerificationError,
    VerifiedWorkspaceCapabilityTicket, prepare_ticket_verification,
};

use crate::peer_errors::PeerError;
use crate::tls_identity_files::TlsIdentityFiles;

/// A daemon identity written where the daemon reads its TLS files.
pub struct MlDsa65DaemonIdentity {
    raw_public_key: Box<[u8; ML_DSA_65_PUBLIC_KEY_BYTES]>,
    files: TlsIdentityFiles,
}

impl MlDsa65DaemonIdentity {
    /// Makes a new ML-DSA-65 key and writes its certificate and private key
    /// as `<label>.crt` and `<label>.key` in `directory`.
    pub fn generate(directory: &Path, label: &str) -> Result<Self, PeerError> {
        let identity_error = |error: rcgen::Error| PeerError::Identity(error.to_string());
        let key_pair = KeyPair::generate_for(&PKCS_ML_DSA_65).map_err(identity_error)?;
        let raw = key_pair.public_key_raw().to_vec();
        let len = raw.len();
        let raw_public_key = raw
            .into_boxed_slice()
            .try_into()
            .map_err(|_| PeerError::Identity(format!("ML-DSA-65 public key of {len} bytes")))?;
        let certificate = CertificateParams::new(vec!["localhost".to_owned()])
            .map_err(identity_error)?
            .self_signed(&key_pair)
            .map_err(identity_error)?;
        let certificate_path: PathBuf = directory.join(format!("{label}.crt"));
        let private_key_path: PathBuf = directory.join(format!("{label}.key"));
        std::fs::write(&certificate_path, certificate.pem())?;
        write_private_key(&private_key_path, key_pair.serialize_pem().as_bytes())?;
        Ok(Self {
            raw_public_key,
            files: TlsIdentityFiles {
                certificate: certificate_path,
                private_key: private_key_path,
            },
        })
    }

    /// Reads an identity a previous `generate` (or the daemon's installer) wrote: the raw
    /// public key is derived from the PKCS #8 private key, so the key the gateway pins is the
    /// key the daemon signs its handshakes with. A key that is not ML-DSA-65 is refused; the
    /// error never carries the key's bytes.
    pub fn load(certificate: &Path, private_key: &Path) -> Result<Self, PeerError> {
        if !std::fs::metadata(certificate)?.is_file() {
            return Err(PeerError::Identity(
                "the certificate is not a file".to_owned(),
            ));
        }
        let pem = std::fs::read_to_string(private_key)?;
        let der = pkcs8_der_from_pem(&pem).ok_or_else(|| {
            PeerError::Identity("the private key is not one PEM PRIVATE KEY block".to_owned())
        })?;
        let key_pair = PqdsaKeyPair::from_pkcs8(&ML_DSA_65_SIGNING, &der).map_err(|_| {
            PeerError::Identity("the private key is not an ML-DSA-65 key".to_owned())
        })?;
        let raw = key_pair.public_key().as_ref();
        let len = raw.len();
        let raw_public_key = raw
            .to_vec()
            .into_boxed_slice()
            .try_into()
            .map_err(|_| PeerError::Identity(format!("ML-DSA-65 public key of {len} bytes")))?;
        Ok(Self {
            raw_public_key,
            files: TlsIdentityFiles {
                certificate: certificate.to_path_buf(),
                private_key: private_key.to_path_buf(),
            },
        })
    }

    /// The raw key the gateway pins.
    pub fn raw_public_key(&self) -> &[u8; ML_DSA_65_PUBLIC_KEY_BYTES] {
        &self.raw_public_key
    }

    pub fn tls_files(&self) -> &TlsIdentityFiles {
        &self.files
    }
}

const PRIVATE_KEY_BEGIN: &str = "-----BEGIN PRIVATE KEY-----";
const PRIVATE_KEY_END: &str = "-----END PRIVATE KEY-----";

/// The DER bytes of the one `PRIVATE KEY` block in `pem`, or `None` for anything else.
fn pkcs8_der_from_pem(pem: &str) -> Option<Vec<u8>> {
    let body = pem.trim().strip_prefix(PRIVATE_KEY_BEGIN)?;
    let body = body.strip_suffix(PRIVATE_KEY_END)?;
    let base64_text: String = body.split_whitespace().collect();
    base64::engine::general_purpose::STANDARD
        .decode(base64_text)
        .ok()
}

/// Writes a private key only its owner may read (0600 on Unix), into a new
/// file: an existing key is never overwritten.
fn write_private_key(path: &Path, pem: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    std::io::Write::write_all(&mut file, pem)
}

/// The refusal the daemon sends for each way Central's ticket check fails.
pub fn ticket_refusal(error: TicketVerificationError) -> TicketRefusalReason {
    match error {
        TicketVerificationError::TokenTooLarge | TicketVerificationError::MalformedTicket => {
            TicketRefusalReason::Malformed
        }
        TicketVerificationError::InvalidTimeWindow => TicketRefusalReason::Expired,
        TicketVerificationError::AuthorityMismatch | TicketVerificationError::UnknownPerson => {
            TicketRefusalReason::WrongTarget
        }
        TicketVerificationError::UnknownKeyId | TicketVerificationError::KeyNotUsable => {
            TicketRefusalReason::RevokedOrStaleFence
        }
        TicketVerificationError::InvalidSignature => TicketRefusalReason::InvalidSignature,
    }
}

/// Decodes, binds and verifies a ticket: Central's checks in order, then the
/// ML-DSA-65 signature over the domain-prefixed body, with no context
/// string. The signature is checked only after every other check passed.
pub fn verify_ml_dsa_65_ticket(
    token: &[u8],
    authority: &AuthorityContext<'_>,
    now_unix_ms: u64,
) -> Result<VerifiedWorkspaceCapabilityTicket, TicketRefusalReason> {
    let pending =
        prepare_ticket_verification(token, authority, now_unix_ms).map_err(ticket_refusal)?;
    let key = UnparsedPublicKey::new(&ML_DSA_65, pending.public_key().as_slice());
    let outcome = match key.verify(pending.signed_message(), pending.signature()) {
        Ok(()) => SignatureCheckOutcome::Valid,
        Err(_) => SignatureCheckOutcome::Invalid,
    };
    pending.finish(outcome).map_err(ticket_refusal)
}

#[cfg(test)]
#[path = "ml_dsa_identity_test.rs"]
mod tests;
