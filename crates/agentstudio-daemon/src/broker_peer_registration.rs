use agentstudio_link_quiche::{DaemonAuthority, MlDsa65DaemonIdentity};
use agentstudio_router_broker::peer_transport::BrokerStream;
use agentstudio_router_broker::{
    broker_wire::{
        BrokerOpeningRequest, RegistrationProof, RegistrationReply, read_control, write_control,
    },
    cdhash_manifest::decode_hex,
    is_v7,
    peer_pop::transcript,
    peer_transport::BrokerEndpoint,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::{io, net::SocketAddr, time::Duration};
use tokio::io::AsyncReadExt;
use uuid::Uuid;

pub struct DaemonPeerRegistrationClient {
    pub endpoint: BrokerEndpoint,
    pub machine_id: Uuid,
    pub organization_id: Uuid,
}
pub struct PeerLease {
    socket: BrokerStream,
    generation: u64,
    authority: DaemonAuthority,
}
impl PeerLease {
    pub fn serving_generation(&self) -> u64 {
        self.generation
    }
    pub async fn wait_for_loss(mut self) -> io::Result<()> {
        self.socket.read_u8().await?;
        Err(io::ErrorKind::InvalidData.into())
    }
}
impl Drop for PeerLease {
    fn drop(&mut self) {
        self.authority.update_fence(|fence| {
            if fence.daemon_identity_generation == self.generation {
                fence.daemon_identity_generation = 0;
                fence.feed_epoch = None;
            }
        });
    }
}
impl DaemonPeerRegistrationClient {
    pub async fn register(
        &self,
        identity: &MlDsa65DaemonIdentity,
        address: SocketAddr,
        authority: &DaemonAuthority,
    ) -> io::Result<PeerLease> {
        let clock = authority.clock();
        let invalid = io::ErrorKind::InvalidData;
        if !address.ip().is_loopback() || address.port() == 0 || !is_v7(self.machine_id) {
            return Err(invalid.into());
        }
        let handshake = async {
            let mut socket = self.endpoint.connect().await?;
            let key = identity.raw_public_key();
            write_control(
                &mut socket,
                &BrokerOpeningRequest::RegisterDaemonPeerStart {
                    protocol_version: 1,
                    machine_id: self.machine_id,
                    ml_dsa65_public_key_base64: STANDARD.encode(key),
                    loopback_udp_addr: address,
                },
            )
            .await?;
            let RegistrationReply::Challenge {
                nonce_hex,
                expires_after_ms: 5000,
            } = read_control(&mut socket).await?
            else {
                return Err(invalid.into());
            };
            let nonce = decode_hex(&nonce_hex).ok_or(invalid)?;
            let proof = identity
                .sign_pop(&transcript(self.machine_id, address, &nonce, key))
                .map_err(|_| invalid)?;
            write_control(
                &mut socket,
                &RegistrationProof::RegisterDaemonPeerProof {
                    signature_base64: STANDARD.encode(proof),
                },
            )
            .await?;
            let RegistrationReply::Registered {
                broker_epoch,
                machine_id,
                organization_id,
                identity_key_id,
                serving_generation,
                not_after_unix_ms,
            } = read_control(&mut socket).await?
            else {
                return Err(invalid.into());
            };
            if !is_v7(broker_epoch)
                || !is_v7(identity_key_id)
                || machine_id != self.machine_id
                || organization_id != self.organization_id
                || serving_generation == 0
                || not_after_unix_ms <= clock.now_unix_ms()
            {
                return Err(invalid.into());
            }
            authority.update_fence(|fence| fence.daemon_identity_generation = serving_generation);
            Ok(PeerLease {
                socket,
                generation: serving_generation,
                authority: authority.clone(),
            })
        };
        tokio::select! {biased;
        ()=clock.sleep_until(clock.now().after(Duration::from_secs(5)))=>Err(io::ErrorKind::TimedOut.into()),
        result=handshake=>result,
        }
    }
}
