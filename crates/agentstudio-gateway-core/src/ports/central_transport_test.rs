use super::{DialStage, DialStageSlot, TransportDialStage};

#[test]
fn timeout_labels_follow_the_last_stage_recorded_by_the_transport() {
    let stage = DialStageSlot::new_acquire();
    assert_eq!(stage.current(), DialStage::AcquireCredential);
    assert_eq!(stage.current().to_string(), "acquire-credential");
    for (transport, expected, label) in [
        (
            TransportDialStage::DnsResolve,
            DialStage::DnsResolve,
            "dns-resolve",
        ),
        (
            TransportDialStage::TcpConnect,
            DialStage::TcpConnect,
            "tcp-connect",
        ),
        (
            TransportDialStage::TlsHandshake,
            DialStage::TlsHandshake,
            "tls-handshake",
        ),
        (
            TransportDialStage::WebSocketUpgrade,
            DialStage::WebSocketUpgrade,
            "websocket-upgrade",
        ),
    ] {
        stage.record_transport_stage(transport);
        assert_eq!(stage.current(), expected);
        assert_eq!(stage.current().to_string(), label);
    }
}
