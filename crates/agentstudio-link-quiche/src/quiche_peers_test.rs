use super::*;
use crate::{TokioLinkClock, scripted_peer::PeerSource};
use std::time::Duration;
use tokio_quiche::quic::ConnectionHook;

fn fixture() -> (DaemonHandle, Arc<dyn LinkClock>) {
    (
        DaemonHandle::new(
            Arc::new(Mutex::new(PeerSource::default())),
            NegativeControls::none(),
        ),
        Arc::new(TokioLinkClock::starting_now(0)),
    )
}

#[tokio::test]
async fn saturated_listener_refuses_the_next_connection_then_drains_all_queues() {
    let (handle, clock) = fixture();
    let identity = MlDsa65DaemonIdentity::generate_ephemeral().unwrap();
    let server = start_daemon(
        "127.0.0.1:0".parse().unwrap(),
        WindowProfile::Narrow,
        handle.clone(),
        &identity,
        clock.clone(),
    )
    .await
    .unwrap();
    let mut peers = Vec::new();
    for _ in 0..32 {
        let (gateway, mut outputs) = GatewayHandle::new(clock.clone(), NegativeControls::none());
        connect_gateway(&gateway, server.local_addr, WindowProfile::Narrow)
            .await
            .unwrap();
        assert!(matches!(
            outputs.recv().await,
            Some(crate::GatewayOutput::HelloAccepted { .. })
        ));
        peers.push((gateway, outputs));
    }
    assert_eq!(lock(&handle.queues).len(), 32);
    let (extra, _outputs) = GatewayHandle::new(clock.clone(), NegativeControls::none());
    let attempted = connect_gateway(&extra, server.local_addr, WindowProfile::Narrow);
    tokio::select! {
        result=attempted=>assert!(result.is_err()),
        ()=async{while handle.stats().connections_refused_at_capacity==0{tokio::task::yield_now().await;}}=>{}
        ()=clock.sleep_until(clock.now().after(Duration::from_secs(10)))=>panic!("overload was never observed"),
    }
    assert!(handle.stats().connections_refused_at_capacity > 0);
    assert_eq!(handle.next_serial.load(Ordering::Relaxed), 33);
    server.shutdown().await;
    assert!(lock(&handle.queues).is_empty());
    drop(peers);
}

#[tokio::test]
async fn classical_only_gateway_cannot_negotiate_with_the_ram_listener() {
    struct Classical(Mutex<Option<boring::ssl::SslContextBuilder>>);
    impl ConnectionHook for Classical {
        fn create_custom_ssl_context_builder(
            &self,
            _paths: tokio_quiche::settings::TlsCertificatePaths<'_>,
        ) -> Option<boring::ssl::SslContextBuilder> {
            self.0.lock().ok()?.take()
        }
    }
    let (handle, clock) = fixture();
    let identity = MlDsa65DaemonIdentity::generate_ephemeral().unwrap();
    let server = start_daemon(
        "127.0.0.1:0".parse().unwrap(),
        WindowProfile::Narrow,
        handle.clone(),
        &identity,
        clock.clone(),
    )
    .await
    .unwrap();
    let (gateway, _outputs) = GatewayHandle::new(clock.clone(), NegativeControls::none());
    let (side, wake) = gateway.side_for(gateway.dial().unwrap());
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    socket.connect(server.local_addr).await.unwrap();
    let mut builder = crate::tls_pin_hook::UnpinnedHook::new()
        .unwrap()
        .create_custom_ssl_context_builder(unread_paths())
        .unwrap();
    builder.set_curves_list("X25519").unwrap();
    let params = ConnectionParams::new_client(
        link_quic_settings(WindowProfile::Narrow, LinkEndpointRole::GatewayDialer),
        Some(unread_paths()),
        Hooks {
            connection_hook: Some(Arc::new(Classical(Mutex::new(Some(builder))))),
        },
    );
    let result = connect_with_config(
        Socket::try_from(socket).unwrap(),
        None,
        &params,
        LinkQuicApp::new(side, wake, clock.clone()),
    )
    .await;
    assert!(result.is_err());
    assert!(handle.next_serial.load(Ordering::Relaxed) > 1);
    connect_gateway(
        &GatewayHandle::new(clock, NegativeControls::none()).0,
        server.local_addr,
        WindowProfile::Narrow,
    )
    .await
    .unwrap();
    server.shutdown().await;
}

#[test]
fn listener_hands_off_a_valid_ticketless_context_once() {
    let identity = MlDsa65DaemonIdentity::generate_ephemeral().unwrap();
    let hook = DaemonTlsHook::new(&identity).unwrap();
    let builder = hook
        .create_custom_ssl_context_builder(unread_paths())
        .unwrap();
    assert!(
        builder
            .options()
            .contains(boring::ssl::SslOptions::NO_TICKET)
    );
    assert!(
        hook.create_custom_ssl_context_builder(unread_paths())
            .is_none()
    );
}
