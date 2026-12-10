//! Where a daemon's TLS certificate and private key live on disk, and the
//! self-signed identity the pre-introduction suites use.

use std::path::{Path, PathBuf};

use crate::peer_errors::PeerError;

/// A daemon's certificate and private key files. The introduced daemon's are
/// ML-DSA-65 (`MlDsa65DaemonIdentity`); `write_tls_identity` writes the
/// self-signed identity of the suites that dial without an introduction.
pub struct TlsIdentityFiles {
    pub certificate: PathBuf,
    pub private_key: PathBuf,
}

pub fn write_tls_identity(directory: &Path) -> Result<TlsIdentityFiles, PeerError> {
    let identity = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()])
        .map_err(|error| PeerError::Identity(error.to_string()))?;
    let certificate = directory.join("link-daemon.crt");
    let private_key = directory.join("link-daemon.key");
    std::fs::write(&certificate, identity.cert.pem())?;
    std::fs::write(&private_key, identity.signing_key.serialize_pem())?;
    Ok(TlsIdentityFiles {
        certificate,
        private_key,
    })
}
