//! Public diagnostics for a synthetic fixture operator. Never an authority input.
use crate::anchored_parent::anchored_parent;
use base64::Engine as _;
use rustix::fs::{AtFlags, Mode, OFlags, openat, renameat, unlinkat};
use std::{
    io::{self, Write},
    net::SocketAddr,
    path::Path,
};
use uuid::Uuid;

#[derive(serde::Serialize)]
pub struct PeerDiagnostic {
    pub address: SocketAddr,
    pub serving_generation: u64,
    pub machine_id: Uuid,
    pub organization_id: Uuid,
    pub public_key_base64: String,
}

impl PeerDiagnostic {
    pub fn for_listener(
        address: SocketAddr,
        serving_generation: u64,
        machine_id: Uuid,
        organization_id: Uuid,
        identity: &agentstudio_link_quiche::MlDsa65DaemonIdentity,
    ) -> Self {
        Self {
            address,
            serving_generation,
            machine_id,
            organization_id,
            public_key_base64: base64::engine::general_purpose::STANDARD
                .encode(identity.raw_public_key()),
        }
    }
    pub fn publish(&self, path: &Path) -> io::Result<()> {
        let (parent, name) = anchored_parent(path)?;
        let mut nonce = [0_u8; 16];
        aws_lc_rs::rand::fill(&mut nonce)
            .map_err(|_| io::Error::other("diagnostic filename generation failed"))?;
        let pending = format!(".peer-{}.tmp", Uuid::from_bytes(nonce));
        let fd = openat(
            &parent,
            pending.as_str(),
            OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::WRONLY,
            Mode::from_raw_mode(0o600),
        )?;
        let mut file = std::fs::File::from(fd);
        let mut publish = || -> io::Result<()> {
            file.write_all(&serde_json::to_vec(self)?)?;
            file.sync_all()?;
            renameat(&parent, pending.as_str(), &parent, name)?;
            Ok(())
        };
        let result = publish();
        if result.is_err() {
            let _ = unlinkat(&parent, pending.as_str(), AtFlags::empty());
        }
        result
    }
}
