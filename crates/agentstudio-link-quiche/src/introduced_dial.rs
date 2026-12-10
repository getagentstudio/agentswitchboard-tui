//! The gateway's dial through Central's introduction (R40; pq-cryptography
//! R4, R5, M9): it reads the machine's current record from the directory
//! first and opens no socket when there is none; it dials only that
//! record's address; the TLS handshake must prove the record's ML-DSA-65
//! key; and the connection presents the workspace ticket only after the
//! daemon accepted its hello and the presentation gate passed.

use std::net::SocketAddr;
use std::sync::Arc;

use agentstudio_link_core::PeerIdentity;
use agentstudio_link_wire::{ConnectionNumber, WorkspaceTicketBytes};
use tokio::net::UdpSocket;
use tokio_quiche::quic::connect_with_config;
use tokio_quiche::settings::{CertificateKind, Hooks, TlsCertificatePaths};
use tokio_quiche::socket::Socket;
use tokio_quiche::{ConnectionParams, QuicResult};
use workspace_capability_ticket::MachineId;

use crate::peer_directory_feed::PeerDirectory;
use crate::peer_errors::PeerError;
use crate::quiche_app::LinkQuicApp;
use crate::quiche_peers::GatewayHandle;
use crate::tls_pin_hook::{IntroductionGate, PinVerifierHook};
use crate::transport_settings::{EffectiveQuicheConfigReceipt, WindowProfile, link_quic_settings};

/// tokio-quiche builds the hook's TLS context only when the client names
/// certificate paths; the pin hook never reads them.
const UNREAD_BY_PIN_HOOK: &str = "unread-by-pin-hook";

/// An introduced connection whose handshake proved the pinned key.
#[derive(Debug)]
pub struct IntroducedDial {
    pub connection: ConnectionNumber,
    /// The record dialled: its address and the key the far end proved.
    pub pin: PeerIdentity,
    pub receipt: EffectiveQuicheConfigReceipt,
}

/// Dials `machine_id` as Central's directory introduces it, presenting
/// `ticket` once the far end proved its key and accepted the hello.
pub async fn connect_gateway_introduced(
    handle: &GatewayHandle,
    directory: &PeerDirectory,
    machine_id: MachineId,
    ticket: WorkspaceTicketBytes,
    profile: WindowProfile,
) -> Result<IntroducedDial, PeerError> {
    // The directory first: no current record, no socket.
    let pin = directory
        .dial_target(machine_id, handle.clock().now_unix_ms())
        .map_err(PeerError::IdentityNotCurrent)?;
    let number = handle
        .dial_presenting(ticket)
        .ok_or(PeerError::DialRefused)?;
    let settings = link_quic_settings(profile);
    let receipt = EffectiveQuicheConfigReceipt::read(profile, &settings);
    let hook = Arc::new(PinVerifierHook::new(&pin));
    let gate = IntroductionGate {
        pin: pin.clone(),
        directory: directory.clone(),
    };
    let result: QuicResult<_> = async {
        // A loopback record is dialled from loopback; any other address
        // from whichever interface routes to it.
        let target = pin.address().ip();
        let bind: SocketAddr = match (target.is_ipv6(), target.is_loopback()) {
            (true, true) => "[::1]:0".parse()?,
            (true, false) => "[::]:0".parse()?,
            (false, true) => "127.0.0.1:0".parse()?,
            (false, false) => "0.0.0.0:0".parse()?,
        };
        let socket = UdpSocket::bind(bind).await?;
        // Only the address Central gave for this machine.
        socket.connect(pin.address()).await?;
        let socket: Socket<_, _> = Socket::try_from(socket)?;
        let params = ConnectionParams::new_client(
            settings,
            Some(TlsCertificatePaths {
                cert: UNREAD_BY_PIN_HOOK,
                private_key: UNREAD_BY_PIN_HOOK,
                kind: CertificateKind::X509,
            }),
            Hooks {
                connection_hook: Some(hook.clone()),
            },
        );
        let (side, wake) = handle.introduced_side_for(number, pin.clone(), directory.clone());
        let app = LinkQuicApp::new(side, wake, handle.clock().clone())
            .with_introduction_gate(gate)
            .with_authority_wake(directory.subscribe());
        connect_with_config(socket, Some("localhost"), &params, app).await
    }
    .await;
    match result {
        Ok(_connection) => Ok(IntroducedDial {
            connection: number,
            pin,
            receipt,
        }),
        Err(error) => {
            handle.dial_failed(number);
            Err(PeerError::HandshakeRefused {
                verdicts: hook.verdicts(),
                error: error.to_string(),
            })
        }
    }
}
