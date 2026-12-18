use aws_lc_rs::signature::{ML_DSA_65, UnparsedPublicKey};
use std::net::SocketAddr;
use uuid::Uuid;

pub fn transcript(
    machine: Uuid,
    address: SocketAddr,
    nonce: &[u8; 32],
    key: &[u8; 1952],
) -> Vec<u8> {
    [
        b"switchboard-daemon-peer-pop-v1\0".as_slice(),
        machine.as_bytes(),
        address.to_string().as_bytes(),
        b"\0",
        nonce,
        key,
    ]
    .concat()
}
pub fn verify(
    machine: Uuid,
    address: SocketAddr,
    nonce: &[u8; 32],
    key: &[u8; 1952],
    signature: &[u8],
) -> bool {
    UnparsedPublicKey::new(&ML_DSA_65, key.as_slice())
        .verify(&transcript(machine, address, nonce, key), signature)
        .is_ok()
}
#[cfg(test)]
#[path = "peer_pop_test.rs"]
mod tests;
