//! The daemon's ML-DSA-65 identity and the check of Central's ML-DSA-65
//! workspace ticket (pq-cryptography R4, R5; DEL-02 receipt §7).
//!
//! The identity is a raw 1,952-byte ML-DSA-65 key made by aws-lc-rs and
//! wrapped in a self-signed X.509 certificate by rcgen: the certificate is
//! only a carrier for TLS 1.3, and the gateway pins the raw key, never a
//! chain. The ticket check runs Central's v1 decoding and authority binding
//! (`workspace-capability-ticket`) and completes it with an empty-context
//! ML-DSA-65 signature verification.

use boring::{
    pkey::{PKey, Private},
    ssl::{SslContextBuilder, SslVerifyMode},
    x509::X509,
};
use rcgen::{DistinguishedName, PublicKeyData, SignatureAlgorithm, SigningKey};
#[cfg(any(test, feature = "test-support"))]
use std::path::Path;
use zeroize::Zeroizing;

use agentstudio_link_wire::TicketRefusalReason;
use aws_lc_rs::signature::{
    KeyPair as _, ML_DSA_65, ML_DSA_65_SIGNING, PqdsaKeyPair, UnparsedPublicKey,
};
#[cfg(any(test, feature = "test-support"))]
use base64::Engine as _;
use rcgen::{CertificateParams, PKCS_ML_DSA_65};
use workspace_capability_ticket::{
    AuthorityContext, ML_DSA_65_PUBLIC_KEY_BYTES, SignatureCheckOutcome, TicketVerificationError,
    VerifiedWorkspaceCapabilityTicket, prepare_ticket_verification,
};

use crate::peer_errors::PeerError;
#[cfg(any(test, feature = "test-support"))]
use crate::tls_identity_files::TlsIdentityFiles;

pub(crate) fn link_tls_builder() -> Result<SslContextBuilder, PeerError> {
    use boring::ssl::{SslMethod, SslOptions, SslVersion};
    let mut builder = SslContextBuilder::new(SslMethod::tls())?;
    builder.set_min_proto_version(Some(SslVersion::TLS1_3))?;
    builder.set_curves_list("X25519MLKEM768")?;
    builder.set_options(SslOptions::NO_TICKET);
    Ok(builder)
}

struct CarrierSigner(PqdsaKeyPair);

impl PublicKeyData for CarrierSigner {
    fn der_bytes(&self) -> &[u8] {
        self.0.public_key().as_ref()
    }
    fn algorithm(&self) -> &'static SignatureAlgorithm {
        &PKCS_ML_DSA_65
    }
}
impl SigningKey for CarrierSigner {
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, rcgen::Error> {
        let mut signature = vec![0; self.0.algorithm().signature_len()];
        let written = self
            .0
            .sign(message, &mut signature)
            .map_err(|_| rcgen::Error::RemoteKeyError)?;
        signature.truncate(written);
        Ok(signature)
    }
}

pub struct MlDsa65DaemonIdentity {
    raw_public_key: Box<[u8; ML_DSA_65_PUBLIC_KEY_BYTES]>,
    certificate: X509,
    private_key: PKey<Private>,
}
impl MlDsa65DaemonIdentity {
    pub fn generate_ephemeral() -> Result<Self, PeerError> {
        let signer = CarrierSigner(
            PqdsaKeyPair::generate(&ML_DSA_65_SIGNING)
                .map_err(|_| PeerError::Identity("ML-DSA-65 key generation failed".into()))?,
        );
        let mut params = CertificateParams::default();
        params.distinguished_name = DistinguishedName::new();
        params.serial_number = Some(vec![1].into());
        let leaf = params
            .self_signed(&signer)
            .map_err(|e| PeerError::Identity(e.to_string()))?;
        let certificate = X509::from_der(leaf.der())?;
        let private_key = {
            let der = Zeroizing::new(
                signer
                    .0
                    .to_pkcs8v1()
                    .map_err(|_| PeerError::Identity("ML-DSA-65 encoding failed".into()))?
                    .as_ref()
                    .to_vec(),
            );
            PKey::private_key_from_pkcs8(&der)?
        };
        let raw_public_key: Box<[u8; ML_DSA_65_PUBLIC_KEY_BYTES]> = signer
            .der_bytes()
            .to_vec()
            .into_boxed_slice()
            .try_into()
            .map_err(|_| PeerError::Identity("invalid ML-DSA-65 public key length".into()))?;
        let mut bytes = vec![0; ML_DSA_65_PUBLIC_KEY_BYTES];
        if private_key.raw_public_key(&mut bytes)? != raw_public_key.as_slice()
            || certificate.public_key()?.raw_public_key(&mut bytes)? != raw_public_key.as_slice()
        {
            return Err(PeerError::Identity("ML-DSA-65 public key mismatch".into()));
        }
        Ok(Self {
            raw_public_key,
            certificate,
            private_key,
        })
    }

    /// Boring 5.6.1 exposes ML-DSA via EVP. Use the TLS key directly for
    /// empty-context, one-shot signing, without exporting its private bytes.
    pub fn sign_pop(&self, transcript: &[u8]) -> Result<Vec<u8>, PeerError> {
        Ok(boring::sign::Signer::new_without_digest(&self.private_key)?
            .sign_oneshot_to_vec(transcript)?)
    }
    pub fn raw_public_key(&self) -> &[u8; ML_DSA_65_PUBLIC_KEY_BYTES] {
        &self.raw_public_key
    }

    pub(crate) fn build_server_ssl_context_builder(&self) -> Result<SslContextBuilder, PeerError> {
        let mut builder = link_tls_builder()?;
        builder.set_sigalgs_list("mldsa65")?;
        builder.set_verify(SslVerifyMode::NONE);
        builder.set_certificate(&self.certificate)?;
        builder.set_private_key(&self.private_key)?;
        builder.check_private_key()?;
        Ok(builder)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn generate(directory: &Path, label: &str) -> Result<DiskIdentityFixture, PeerError> {
        let identity = Self::generate_ephemeral()?;
        let files = TlsIdentityFiles {
            certificate: directory.join(format!("{label}.crt")),
            private_key: directory.join(format!("{label}.key")),
        };
        write_private_key(
            &files.private_key,
            &Zeroizing::new(identity.private_key.private_key_to_pem_pkcs8()?),
        )?;
        std::fs::write(&files.certificate, identity.certificate.to_pem()?)?;
        Ok(DiskIdentityFixture {
            raw: *identity.raw_public_key(),
            files,
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn load(certificate: &Path, private_key: &Path) -> Result<DiskIdentityFixture, PeerError> {
        let pem = Zeroizing::new(std::fs::read_to_string(private_key)?);
        let encoded: String = pem
            .trim()
            .strip_prefix("-----BEGIN PRIVATE KEY-----")
            .and_then(|body| body.strip_suffix("-----END PRIVATE KEY-----"))
            .ok_or_else(|| PeerError::Identity("invalid PEM".into()))?
            .split_whitespace()
            .collect();
        let der = Zeroizing::new(
            base64::engine::general_purpose::STANDARD
                .decode(Zeroizing::new(encoded).as_bytes())
                .map_err(|_| PeerError::Identity("invalid PEM".into()))?,
        );
        let pair = PqdsaKeyPair::from_pkcs8(&ML_DSA_65_SIGNING, &der)
            .map_err(|_| PeerError::Identity("the private key is not an ML-DSA-65 key".into()))?;
        let raw = pair
            .public_key()
            .as_ref()
            .try_into()
            .map_err(|_| PeerError::Identity("bad public key length".into()))?;
        let leaf = X509::from_pem(&std::fs::read(certificate)?)?;
        if leaf
            .public_key()?
            .raw_public_key(&mut vec![0; ML_DSA_65_PUBLIC_KEY_BYTES])?
            != pair.public_key().as_ref()
        {
            return Err(PeerError::Identity("certificate mismatch".into()));
        }
        Ok(DiskIdentityFixture {
            raw,
            files: TlsIdentityFiles {
                certificate: certificate.into(),
                private_key: private_key.into(),
            },
        })
    }
}
#[cfg(any(test, feature = "test-support"))]
pub struct DiskIdentityFixture {
    raw: [u8; ML_DSA_65_PUBLIC_KEY_BYTES],
    files: TlsIdentityFiles,
}
#[cfg(any(test, feature = "test-support"))]
impl DiskIdentityFixture {
    pub fn raw_public_key(&self) -> &[u8; ML_DSA_65_PUBLIC_KEY_BYTES] {
        &self.raw
    }
    pub fn tls_files(&self) -> &TlsIdentityFiles {
        &self.files
    }
}

#[cfg(any(test, feature = "test-support"))]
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
