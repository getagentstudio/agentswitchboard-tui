use crate::{Fd3GatewayBackend, Fd3HttpClient, Fd3MuxClient};
use agentstudio_gateway_contract::session_contract::{EndpointRef, SessionRef};
use agstui_driving_core::{BackendError, GatewayBackendPort};
use futures_util::StreamExt;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};

#[tokio::test]
async fn protocol_error_preserves_the_gateway_message() {
    protocol_error("invalidFrame").await;
}
#[tokio::test]
async fn oversized_message_ends_the_stream_without_transport_loss() {
    protocol_error("frameTooLarge").await;
}
async fn protocol_error(code: &str) {
    let (io, mut peer) = duplex(4096);
    let (mux, driver) = Fd3MuxClient::new(io);
    let job = tokio::spawn(driver);
    let backend = Fd3GatewayBackend::new(Arc::new(Fd3HttpClient::new(mux)));
    let target = SessionRef {
        endpoint: EndpointRef {
            service_id: "00000000-0000-0000-0000-000000000001".into(),
            endpoint_id: "codex-local".into(),
        },
        session_id: "ses_demo".into(),
    };
    let gateway = async {
        let mut open = [0; 9];
        peer.read_exact(&mut open).await.unwrap();
        assert_eq!(open, [1, 0, 0, 0, 1, 0, 0, 0, 0]);
        let (id, op, _) = crate::fd3_mux_protocol::read_frame(&mut peer, || 1)
            .await
            .unwrap();
        assert_eq!((id, op), (1, crate::fd3_mux_protocol::Op::Data));
        let event = concat!(
            "event: protocolError\n",
            "data: {\"code\":\"frameTooLarge\",\"message\":\"Item frame exceeds the 512 KiB protocol limit\"}\n\n"
        );
        let event = event.replace("frameTooLarge", code);
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{event}",
            event.len()
        );
        peer.write_u32_le(1).await.unwrap();
        peer.write_u8(2).await.unwrap();
        peer.write_u32_le(u32::try_from(reply.len()).unwrap())
            .await
            .unwrap();
        peer.write_all(reply.as_bytes()).await.unwrap();
    };
    let (stream, ()) = tokio::join!(backend.observe(target), gateway);
    let mut stream = stream.unwrap();
    if code == "frameTooLarge" {
        use agentstudio_gateway_contract::observation_records::{EndReason, SessionObservation};
        assert!(matches!(
            stream.next().await.unwrap().unwrap(),
            SessionObservation::Ended(EndReason::StartAgain)
        ));
    } else {
        assert_eq!(
            stream.next().await.unwrap().unwrap_err(),
            BackendError::Transport {
                message: "gateway protocol error: Item frame exceeds the 512 KiB protocol limit"
                    .into(),
            }
        );
    }
    assert!(stream.next().await.is_none());
    drop(stream);
    drop(backend);
    job.await.unwrap().unwrap();
}
