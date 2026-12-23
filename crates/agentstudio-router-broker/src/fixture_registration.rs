use super::{Change, FixtureBroker, Peer, invalid};
use crate::peer_transport::BrokerStream;
use crate::{
    LEASE_TTL_MS,
    broker_wire::{
        Algorithm, BrokerPeerRecord, RegistrationProof, RegistrationReply, read_control,
        write_control,
    },
    fresh_id,
    hex_encoding::lowercase_hex,
    peer_pop,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::{fs::OpenOptions, io, net::SocketAddr, os::unix::fs::OpenOptionsExt, path::Path};
use tokio::io::AsyncReadExt;

// A fixture reserves each generation with create_new, even across broker restarts.
// An interrupted registration burns a number, never reuses it.
fn reserve(root: &Path, machine: uuid::Uuid) -> io::Result<u64> {
    for generation in 1..=u64::MAX {
        let path = root.join(format!("{machine}.{generation}.generation"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
        {
            Ok(file) => {
                file.sync_all()?;
                std::fs::File::open(root)?.sync_all()?;
                return Ok(generation);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(invalid())
}
pub(super) struct Lease {
    broker: FixtureBroker,
    generation: u64,
}
impl Drop for Lease {
    fn drop(&mut self) {
        let mut state = self.broker.lock();
        if state
            .peer
            .as_ref()
            .is_some_and(|p| p.serving_generation == self.generation)
            && let Some(row) = state.peer.take()
        {
            let _ = state.changes.send(Change::Directory(Peer::PeerWithdrawn {
                broker_epoch: self.broker.epoch,
                cursor: 0,
                machine_id: row.machine_id,
            }));
        }
    }
}
impl Lease {
    pub(super) async fn hold(&self, socket: &mut BrokerStream) -> io::Result<()> {
        loop {
            let remaining = {
                let state = self.broker.lock();
                let peer = state
                    .peer
                    .as_ref()
                    .filter(|p| p.serving_generation == self.generation)
                    .ok_or_else(invalid)?;
                peer.not_after_unix_ms
                    .saturating_sub(LEASE_TTL_MS / 2)
                    .saturating_sub((self.broker.clock.now_ms)())
            };
            tokio::select! {
                biased;
                _ = socket.read_u8() => return Ok(()),
                () = (self.broker.clock.wait_ms)(remaining) => {}
            }
            let mut state = self.broker.lock();
            let peer = state
                .peer
                .as_mut()
                .filter(|p| p.serving_generation == self.generation)
                .ok_or_else(invalid)?;
            let expiry = (self.broker.clock.now_ms)()
                .checked_add(LEASE_TTL_MS)
                .ok_or_else(invalid)?;
            if expiry <= peer.not_after_unix_ms || expiry - LEASE_TTL_MS >= peer.not_after_unix_ms {
                return Err(invalid());
            }
            peer.not_after_unix_ms = expiry;
            let update = Peer::PeerLeaseRenewed {
                broker_epoch: self.broker.epoch,
                cursor: 0,
                machine_id: peer.machine_id,
                identity_key_id: peer.identity_key_id,
                serving_generation: self.generation,
                not_after_unix_ms: expiry,
            };
            let _ = state.changes.send(Change::Directory(update));
        }
    }
}
pub(super) async fn register(
    broker: &FixtureBroker,
    socket: &mut BrokerStream,
    encoded: String,
    address: SocketAddr,
) -> io::Result<Lease> {
    if !address.ip().is_loopback() || address.port() == 0 {
        return Err(invalid());
    }
    let key: [u8; 1952] = STANDARD
        .decode(&encoded)
        .map_err(|_| invalid())?
        .try_into()
        .map_err(|_| invalid())?;
    let mut nonce = [0; 32];
    aws_lc_rs::rand::fill(&mut nonce).map_err(|_| invalid())?;
    write_control(
        socket,
        &RegistrationReply::Challenge {
            nonce_hex: lowercase_hex(&nonce),
            expires_after_ms: 5000,
        },
    )
    .await?;
    let RegistrationProof::RegisterDaemonPeerProof { signature_base64 } =
        read_control(socket).await?;
    let proof = STANDARD.decode(signature_base64).map_err(|_| invalid())?;
    let (machine, org) = {
        let state = broker.lock();
        (state.config.machine, state.config.organization)
    };
    let root = broker.root.clone();
    let generation = tokio::task::spawn_blocking(move || {
        if !peer_pop::verify(machine, address, &nonce, &key, &proof) {
            return Err(invalid());
        }
        reserve(&root, machine)
    })
    .await??;
    let now = (broker.clock.now_ms)();
    let identity = fresh_id(now);
    let expiry = now.checked_add(LEASE_TTL_MS).ok_or_else(invalid)?;
    let entry = BrokerPeerRecord {
        machine_id: machine,
        organization_id: org,
        identity_key_id: identity,
        algorithm: Algorithm::MlDsa65,
        serving_generation: generation,
        ml_dsa65_public_key_base64: encoded,
        udp_addr: address,
        not_after_unix_ms: expiry,
    };
    {
        let mut state = broker.lock();
        if state.peer.is_some() {
            return Err(invalid());
        }
        state.peer = Some(entry.clone());
        let _ = state
            .changes
            .send(Change::Directory(Peer::PeerIdentityChanged {
                broker_epoch: broker.epoch,
                cursor: 0,
                entry,
            }));
    }
    let lease = Lease {
        broker: broker.clone(),
        generation,
    };
    write_control(
        socket,
        &RegistrationReply::Registered {
            broker_epoch: broker.epoch,
            machine_id: machine,
            organization_id: org,
            identity_key_id: identity,
            serving_generation: generation,
            not_after_unix_ms: expiry,
        },
    )
    .await?;
    Ok(lease)
}
